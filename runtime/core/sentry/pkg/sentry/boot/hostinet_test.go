//go:build linux || android

package boot

import (
	"bytes"
	stdcontext "context"
	"errors"
	"net"
	"net/netip"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/gateway"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/socket/hostinet"
)

func TestParseKernelOptionsHostMode(t *testing.T) {
	spec := &specs.Spec{Annotations: map[string]string{gateway.NetworkAnnotation: "host"}}
	opts, err := parseKernelOptions(spec)
	if err != nil || opts.network.mode != gateway.NetworkHost {
		t.Fatalf("host mode options = (%+v, %v)", opts.network, err)
	}
	specPorts := &specs.Spec{Annotations: map[string]string{
		gateway.NetworkAnnotation: "host",
		gateway.PortsAnnotation:   "8080:80",
	}}
	if _, err := parseKernelOptions(specPorts); err == nil {
		t.Fatal("host mode must reject dev.asl.network.ports")
	}
	specExtra := &specs.Spec{Annotations: map[string]string{
		gateway.NetworkAnnotation:    "host",
		"dev.asl.network.extra-nics": "1",
	}}
	if _, err := parseKernelOptions(specExtra); err == nil {
		t.Fatal("host mode must reject dev.asl.network.extra-nics")
	}
}

func TestHostInterfaceProviderSnapshotAndRoutes(t *testing.T) {
	p := newHostInterfaceProvider()
	ifs, err := p.Interfaces()
	if err != nil || len(ifs) == 0 {
		t.Fatalf("Interfaces() = (%v, %v)", ifs, err)
	}
	addrs, err := p.InterfaceAddrs()
	if err != nil || len(addrs) == 0 {
		t.Fatalf("InterfaceAddrs() = (%v, %v)", addrs, err)
	}
	foundLo := false
	for idx, iface := range ifs {
		if idx <= 0 {
			t.Fatalf("non-positive ifindex %d for %q", idx, iface.Name)
		}
		if iface.Name == "lo" {
			foundLo = true
			if iface.MTU == 0 {
				t.Fatalf("lo MTU is 0: %+v", iface)
			}
		}
	}
	if !foundLo {
		t.Fatalf("loopback interface missing from %+v", ifs)
	}
	routes, err := p.Routes()
	if err != nil || len(routes) == 0 {
		t.Fatalf("Routes() = (%d, %v)", len(routes), err)
	}
}

func TestHostNetworkRuntimeOperations(t *testing.T) {
	spec := &specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{gateway.NetworkAnnotation: "host"},
		Root:        &specs.Root{Path: t.TempDir()},
		Process:     &specs.Process{Args: []string{"/bin/true"}, Cwd: "/"},
	}
	runtime, err := New(bootProbePlatform{}, spec, 1, nil, assets.New(nil), t.TempDir(), Sources{})
	if err != nil {
		t.Fatalf("boot.New(host): %v", err)
	}
	defer runtime.Close()

	if _, ok := runtime.Kernel.RootNetworkNamespace().Stack().(*hostinet.Stack); !ok {
		t.Fatalf("root stack = %T, want *hostinet.Stack", runtime.Kernel.RootNetworkNamespace().Stack())
	}

	// Netstack-only mutations fail cleanly with EOPNOTSUPP instead of panicking.
	if err := runtime.AddRoute(Route{Destination: netip.MustParsePrefix("0.0.0.0/0"), Interface: "eth0"}); !errors.Is(err, unix.EOPNOTSUPP) {
		t.Fatalf("AddRoute in host mode = %v, want EOPNOTSUPP", err)
	}
	if err := runtime.Redirect("tcp", netip.MustParseAddrPort("127.0.0.1:80"), netip.MustParseAddrPort("127.0.0.1:8080")); !errors.Is(err, unix.EOPNOTSUPP) {
		t.Fatalf("Redirect in host mode = %v, want EOPNOTSUPP", err)
	}

	// Mark container running so Connect and Checkpoint exercise active-runtime paths.
	runtime.mu.Lock()
	runtime.started = true
	runtime.mu.Unlock()
	defer func() {
		runtime.mu.Lock()
		runtime.started = false
		runtime.mu.Unlock()
	}()

	// Connect in host mode relays TCP directly to the host target.
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ln.Close() }()
	go func() {
		c, err := ln.Accept()
		if err != nil {
			return
		}
		defer func() { _ = c.Close() }()
		buf := make([]byte, 16)
		n, err := c.Read(buf)
		if err == nil {
			_, _ = c.Write(buf[:n])
		}
	}()
	fd, err := runtime.Connect(stdcontext.Background(), "tcp", ln.Addr().(*net.TCPAddr).AddrPort())
	if err != nil {
		t.Fatalf("Connect(host tcp): %v", err)
	}
	defer func() { _ = unix.Close(fd) }()
	if _, err := unix.Write(fd, []byte("ping")); err != nil {
		t.Fatal(err)
	}
	reply := make([]byte, 16)
	_ = unix.SetsockoptTimeval(fd, unix.SOL_SOCKET, unix.SO_RCVTIMEO, &unix.Timeval{Sec: 5})
	n, err := unix.Read(fd, reply)
	if err != nil || !bytes.Equal(reply[:n], []byte("ping")) {
		t.Fatalf("Connect(host tcp) reply = (%q, %v), want ping", reply[:n], err)
	}

	// Checkpoint rejects host mode.
	if err := runtime.Checkpoint(nil, nil, nil, true); err == nil {
		t.Fatal("Checkpoint in host mode must fail")
	}
}
