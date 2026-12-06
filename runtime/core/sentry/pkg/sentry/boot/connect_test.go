//go:build linux || android

package boot

import (
	"context"
	"os"
	"testing"
	"time"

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
	loopbackAddress := tcpip.AddressWithPrefix{Address: tcpip.AddrFrom4([4]byte{127, 0, 0, 1}), PrefixLen: 8}
	if err := s.AddProtocolAddress(1, tcpip.ProtocolAddress{Protocol: ipv4.ProtocolNumber, AddressWithPrefix: loopbackAddress}, stack.AddressProperties{}); err != nil {
		t.Fatal(err)
	}
	s.SetRouteTable([]tcpip.Route{{Destination: loopbackAddress.Subnet(), NIC: 1}})
	server := tcpip.FullAddress{Addr: loopbackAddress.Address, Port: 53}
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
