//go:build linux || android

package boot

import (
	"errors"
	"net"
	"net/netip"
	"testing"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/netring"
	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/netring"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
)

func TestNetworkInterfaceCarriesFramesUntilRemoved(t *testing.T) {
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, assets.New(nil), t.TempDir())
	defer runtime.Close()
	pair, err := netring.NewPair(0)
	if err != nil {
		t.Fatal(err)
	}
	hostCh, err := netring.Open(pair.Host, netring.RoleHost)
	if err != nil {
		netring.CloseFDs(pair.Host)
		netring.CloseFDs(pair.Peer)
		t.Fatal(err)
	}
	defer hostCh.Release()
	mac := net.HardwareAddr{0x02, 0x42, 0xac, 0x11, 0x00, 0x02}
	iface, err := ParseNetworkInterface(&hostedpb.NetworkInterface{
		Name: "eth1", Mac: mac, Mtu: 1500, Addresses: []string{"172.17.0.2/16"},
	})
	if err != nil {
		netring.CloseFDs(pair.Peer)
		t.Fatal(err)
	}
	if err := runtime.AddNetworkInterface(iface, pair.Peer); err != nil {
		t.Fatal(err)
	}
	route, err := ParseRoute(&hostedpb.Route{Destination: "0.0.0.0/0", Gateway: "172.17.0.1", Interface: "eth1"})
	if err != nil {
		t.Fatal(err)
	}
	if err := runtime.AddRoute(route); err != nil {
		t.Fatal(err)
	}
	if err := runtime.AddRoute(route); !errors.Is(err, unix.EEXIST) {
		t.Fatalf("second identical route: %v", err)
	}

	// Sending to the gateway resolves it on the link first.
	s, err := runtime.rootStack()
	if err != nil {
		t.Fatal(err)
	}
	conn, err := gonet.DialUDP(s, nil, &tcpip.FullAddress{Addr: netip.AddrFrom4([4]byte{172, 17, 0, 1}), Port: 9}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = conn.Close() }()
	if _, err := conn.Write([]byte("probe")); err != nil {
		t.Fatal(err)
	}
	var gotFrame []byte
	if n, ok := hostCh.RecvBatch(1, func(_ abi.FrameHeader, frame []byte) {
		gotFrame = append([]byte(nil), frame...)
	}); !ok || n != 1 {
		t.Fatalf("expected initial ARP frame on netring, got n=%d ok=%v", n, ok)
	}
	eth := header.Ethernet(gotFrame)
	if eth.Type() != header.ARPProtocolNumber || eth.SourceAddress() != tcpip.LinkAddress(mac) {
		t.Fatalf("first frame on the link: type %#x from %s", eth.Type(), eth.SourceAddress())
	}

	if err := runtime.RemoveNetworkInterface("eth1"); err != nil {
		t.Fatal(err)
	}
	if _, ok := nicByName(s, "eth1"); ok {
		t.Fatal("eth1 remains after removal")
	}
	if err := runtime.RemoveRoute(route); !errors.Is(err, unix.ENODEV) {
		t.Fatalf("route through a removed interface: %v", err)
	}
	if n, ok := hostCh.RecvBatch(1, func(abi.FrameHeader, []byte) {}); ok || n != 0 {
		t.Fatalf("receiving on the link after removal: n=%d ok=%v", n, ok)
	}
}
