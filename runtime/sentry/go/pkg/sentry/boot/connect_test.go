//go:build linux || android

package boot

import (
	"context"
	"net/netip"
	"os"
	"testing"
	"time"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/link/loopback"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/udp"
)

func TestConnectedDatagramsEndWithTheCaller(t *testing.T) {
	s := stack.New(stack.Options{
		NetworkProtocols:   []stack.NetworkProtocolFactory{ipv4.NewProtocol},
		TransportProtocols: []stack.TransportProtocolFactory{udp.NewProtocol},
	})
	t.Cleanup(s.Destroy)
	if err := s.CreateNIC(1, loopback.New()); err != nil {
		t.Fatal(err)
	}
	loopbackAddress := netip.MustParsePrefix("127.0.0.1/8")
	if err := s.AddProtocolAddress(1, tcpip.ProtocolAddress{Protocol: ipv4.ProtocolNumber, AddressWithPrefix: loopbackAddress}, stack.AddressProperties{}); err != nil {
		t.Fatal(err)
	}
	s.SetRouteTable([]tcpip.Route{{Destination: loopbackAddress.Masked(), NIC: 1}})
	server := tcpip.FullAddress{Addr: loopbackAddress.Addr(), Port: 53}
	echo, err := gonet.DialUDP(s, &server, nil, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = echo.Close() })
	go func() {
		buf := make([]byte, 64)
		for {
			n, from, err := echo.ReadFrom(buf)
			if err != nil {
				return
			}
			_, _ = echo.WriteTo(buf[:n], from)
		}
	}()

	guest, err := gonet.DialUDP(s, nil, &server, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	host, fd, err := socketPair(unix.SOCK_SEQPACKET)
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan struct{})
	go func() {
		relayDatagrams(context.Background(), host, guest)
		close(done)
	}()

	caller := os.NewFile(uintptr(fd), "caller")
	_ = caller.SetDeadline(time.Now().Add(5 * time.Second))
	for _, message := range []string{"first", "second"} {
		if _, err := caller.Write([]byte(message)); err != nil {
			t.Fatal(err)
		}
		buf := make([]byte, 64)
		n, err := caller.Read(buf)
		if err != nil || string(buf[:n]) != message {
			t.Fatalf("reply %q: %v", buf[:n], err)
		}
	}
	_ = caller.Close()
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("the relay outlived the caller's end")
	}
}

func TestRuntimeRedirectAndUnredirect(t *testing.T) {
	spec := &specs.Spec{
		Version: "1.0.2",
		Root:    &specs.Root{Path: t.TempDir()},
		Process: &specs.Process{Args: []string{"/bin/true"}, Cwd: "/"},
	}
	r, err := New(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), Sources{})
	if err != nil {
		t.Fatalf("boot.New: %v", err)
	}
	defer r.Close()

	guest := netip.MustParseAddrPort("127.0.0.1:18080")
	host := netip.MustParseAddrPort("127.0.0.1:28080")
	if err := r.Redirect("tcp", guest, host); err != nil {
		t.Fatalf("Redirect: %v", err)
	}
	if len(r.redirects) != 1 {
		t.Fatalf("redirects after Redirect = %d, want 1", len(r.redirects))
	}
	if err := r.Unredirect("tcp", guest); err != nil {
		t.Fatalf("Unredirect: %v", err)
	}
	if len(r.redirects) != 0 {
		t.Fatalf("redirects after Unredirect = %d, want 0", len(r.redirects))
	}
	// Second Unredirect for the same rule is idempotent.
	if err := r.Unredirect("tcp", guest); err != nil {
		t.Fatalf("second Unredirect: %v", err)
	}
}
