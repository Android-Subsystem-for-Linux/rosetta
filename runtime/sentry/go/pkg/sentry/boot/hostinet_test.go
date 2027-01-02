//go:build linux || android

package boot

import (
	"bytes"
	stdcontext "context"
	"encoding/binary"
	"errors"
	"net"
	"net/netip"
	"sync"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/socket/hostinet"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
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
	runtime, err := New(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), Sources{})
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

type recordingSocketBinder struct {
	mu      sync.Mutex
	calls   int
	failErr error
}

func (b *recordingSocketBinder) BindOutbound(_ int, _ int, _ []byte, _ bool, _ *atomicbitops.Uint64) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.calls++
	return b.failErr
}

func TestHostinetConnectedUDPDynamicRebind(t *testing.T) {
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{gateway.NetworkAnnotation: "host"},
		Root:        &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/true"}, Cwd: "/"},
	}
	runtime, err := New(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), Sources{
		Root: []decorfs.MountOptions{{Source: rootfs}},
	})
	if err != nil {
		t.Fatalf("boot.New(host): %v", err)
	}
	defer runtime.Close()
	if err := runtime.Stage("host-udp-rebind", bootProbeStdio(t)); err != nil {
		t.Fatalf("Stage: %v", err)
	}

	binder := &recordingSocketBinder{}
	stack := runtime.Kernel.RootNetworkNamespace().Stack().(*hostinet.Stack)
	stack.SetSocketBinder(binder)

	ctx := runtime.Kernel.SupervisorContext()
	root := runtime.rootMount.Root(ctx)
	defer root.DecRef(ctx)
	task := newVirtgpuTestTask(t, runtime, ctx, root)

	fd, serr := socket.New(task, linux.AF_INET, linux.SOCK_DGRAM, 0)
	if serr != nil {
		t.Fatalf("socket.New(AF_INET, SOCK_DGRAM): %v", serr)
	}
	defer fd.DecRef(task)
	sock := fd.Impl().(socket.Socket)

	// Connect to a local UDP listener on 127.0.0.1 so SYS_CONNECT + SYS_SENDTO succeed cleanly.
	pc, err := net.ListenPacket("udp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = pc.Close() }()
	udpAddr := pc.LocalAddr().(*net.UDPAddr)
	var sa [16]byte
	binary.NativeEndian.PutUint16(sa[0:2], unix.AF_INET)
	binary.BigEndian.PutUint16(sa[2:4], uint16(udpAddr.Port))
	copy(sa[4:8], udpAddr.IP.To4())

	if serr := sock.Connect(task, sa[:], false); serr != nil {
		t.Fatalf("Connect(UDP): %v", serr)
	}
	if binder.calls != 1 {
		t.Fatalf("binder calls after Connect = %d, want 1", binder.calls)
	}

	// SendMsg on connected UDP with nil destination re-invokes BindOutbound.
	if _, serr := sock.SendMsg(task, usermem.BytesIOSequence([]byte("hi")), nil, 0, false, ktime.Time{}, socket.ControlMessages{}); serr != nil {
		t.Fatalf("SendMsg(connected UDP): %v", serr)
	}
	if binder.calls != 2 {
		t.Fatalf("binder calls after connected SendMsg = %d, want 2", binder.calls)
	}

	// Write(2) on connected UDP also re-invokes BindOutbound (bypassing SendMsg).
	if _, err := fd.Write(task, usermem.BytesIOSequence([]byte("hi")), vfs.WriteOptions{}); err != nil {
		t.Fatalf("Write(connected UDP): %v", err)
	}
	if binder.calls != 3 {
		t.Fatalf("binder calls after connected Write = %d, want 3", binder.calls)
	}

	// Network loss (fail-closed ENETUNREACH) blocks both SendMsg and Write on the connected socket.
	binder.mu.Lock()
	binder.failErr = unix.ENETUNREACH
	binder.mu.Unlock()
	if _, serr := sock.SendMsg(task, usermem.BytesIOSequence([]byte("hi")), nil, 0, false, ktime.Time{}, socket.ControlMessages{}); serr == nil || serr.ToError() != unix.ENETUNREACH {
		t.Fatalf("SendMsg(connected UDP, ENETUNREACH) = %v, want ENETUNREACH", serr)
	}
	if _, err := fd.Write(task, usermem.BytesIOSequence([]byte("hi")), vfs.WriteOptions{}); !errors.Is(err, unix.ENETUNREACH) {
		t.Fatalf("Write(connected UDP, ENETUNREACH) = %v, want ENETUNREACH", err)
	}

	// Disconnecting via AF_UNSPEC clears the cached connectedTarget for both paths.
	binder.mu.Lock()
	binder.failErr = nil
	binder.mu.Unlock()
	var unspec [16]byte
	binary.NativeEndian.PutUint16(unspec[0:2], unix.AF_UNSPEC)
	if serr := sock.Connect(task, unspec[:], false); serr != nil {
		t.Fatalf("Connect(AF_UNSPEC): %v", serr)
	}
	beforeCalls := binder.calls
	_, _ = sock.SendMsg(task, usermem.BytesIOSequence([]byte("hi")), nil, 0, false, ktime.Time{}, socket.ControlMessages{})
	_, _ = fd.Write(task, usermem.BytesIOSequence([]byte("hi")), vfs.WriteOptions{})
	if binder.calls != beforeCalls {
		t.Fatalf("binder called after AF_UNSPEC disconnect: %d -> %d", beforeCalls, binder.calls)
	}
}
