package network

import (
	"context"
	"encoding/binary"
	"errors"
	"io"
	"net/netip"
	"testing"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/netring"
	"golang.org/x/net/dns/dnsmessage"
	"golang.org/x/sys/unix"
)

func roundTripContainerDNS(t *testing.T, h *Host, containerID, name string) dnsmessage.Message {
	t.Helper()
	conn, err := h.dialForContainer(context.Background(), containerID, "udp", "10.0.2.3:53")
	if err != nil {
		t.Fatalf("dialForContainer(%s, 10.0.2.3:53): %v", containerID, err)
	}
	defer func() { _ = conn.Close() }()
	_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
	query, err := (&dnsmessage.Message{
		Header: dnsmessage.Header{ID: 0x3131, RecursionDesired: true},
		Questions: []dnsmessage.Question{{
			Name:  dnsmessage.MustNewName(name),
			Type:  dnsmessage.TypeA,
			Class: dnsmessage.ClassINET,
		}},
	}).Pack()
	if err != nil {
		t.Fatal(err)
	}
	framed := binary.BigEndian.AppendUint16(nil, uint16(len(query)))
	if _, err := conn.Write(append(framed, query...)); err != nil {
		t.Fatal(err)
	}
	var lenBuf [2]byte
	if _, err := io.ReadFull(conn, lenBuf[:]); err != nil {
		t.Fatal(err)
	}
	buf := make([]byte, binary.BigEndian.Uint16(lenBuf[:]))
	if _, err := io.ReadFull(conn, buf); err != nil {
		t.Fatal(err)
	}
	var reply dnsmessage.Message
	if err := reply.Unpack(buf); err != nil {
		t.Fatal(err)
	}
	return reply
}

func TestContainerNetworkBindingIsolationAndDialHost(t *testing.T) {
	h := newHost(t)
	ipA := netip.MustParseAddr("172.20.0.10")
	ipB := netip.MustParseAddr("172.20.0.11")
	h.recordContainerInterface("cid-a", "eth0", []netip.Addr{ipA})
	h.recordContainerInterface("cid-b", "eth0", []netip.Addr{ipB})

	failClosed := gateway.NetworkBinding{Pinned: true, Handle: 0}
	bound := gateway.NetworkBinding{Pinned: true, Handle: 0x42}
	h.SetContainerNetworkBinding("cid-a", failClosed)
	h.SetContainerNetworkBinding("cid-b", bound)

	if got := h.policy.Load().bindingFor(ipA); got != failClosed {
		t.Fatalf("ipA binding = %+v, want %+v", got, failClosed)
	}
	if got := h.policy.Load().bindingFor(ipB); got != bound {
		t.Fatalf("ipB binding = %+v, want %+v", got, bound)
	}

	// Custom bridge DNS upstream (10.0.2.3:53) honors fail-closed for external domains
	// while still answering localhost locally over net.Pipe 2-byte framed DNS.
	if reply := roundTripContainerDNS(t, h, "cid-a", "example.com."); reply.RCode != dnsmessage.RCodeServerFailure {
		t.Fatalf("fail-closed external DNS rcode = %v, want SERVFAIL", reply.RCode)
	}
	if reply := roundTripContainerDNS(t, h, "cid-a", "localhost."); reply.RCode != dnsmessage.RCodeSuccess || len(reply.Answers) != 1 {
		t.Fatalf("fail-closed localhost DNS = %+v", reply)
	}

	// Host-loopback external upstream fails closed with ENETUNREACH when Handle == 0.
	if _, err := h.dialForContainer(context.Background(), "cid-a", "udp", "8.8.8.8:53"); !errors.Is(err, unix.ENETUNREACH) {
		t.Fatalf("fail-closed external upstream err = %v, want ENETUNREACH", err)
	}

	// Pre-canceled context aborts DialContext immediately without dialing.
	canceled, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := h.DialContext(canceled, "udp", "10.0.2.3:53"); !errors.Is(err, context.Canceled) {
		t.Fatalf("DialContext(canceled) err = %v, want context.Canceled", err)
	}

	// Removing interface and clearing binding purges policy entries.
	h.removeContainerInterface("cid-a", "eth0")
	if got := h.policy.Load().bindingFor(ipA); got != (gateway.NetworkBinding{}) {
		t.Fatalf("removed iface ipA binding = %+v, want zero", got)
	}
	h.SetContainerNetworkBinding("cid-b", gateway.NetworkBinding{})
	if got := h.policy.Load().bindingFor(ipB); got != (gateway.NetworkBinding{}) {
		t.Fatalf("cleared ipB binding = %+v, want zero", got)
	}
}

func TestParseProcNamespacePID(t *testing.T) {
	if pid, ok := ParseProcNamespacePID("/proc/4242/ns/net", "net"); !ok || pid != 4242 {
		t.Fatalf("valid path = (%d, %v), want (4242, true)", pid, ok)
	}
	for _, tc := range []struct {
		path string
		kind string
	}{
		{"/proc/0/ns/net", "net"},
		{"/proc/-1/ns/net", "net"},
		{"/proc/4294967296/ns/net", "net"},
		{"/proc/abc/ns/net", "net"},
		{"/proc/42/ns/pid", "net"},
		{"/var/run/netns/custom", "net"},
	} {
		if pid, ok := ParseProcNamespacePID(tc.path, tc.kind); ok {
			t.Fatalf("ParseProcNamespacePID(%q, %q) = (%d, true), want false", tc.path, tc.kind, pid)
		}
	}
}

type stubContainers struct {
	connectCtx   context.Context
	unredirects  [][3]string
	connectError error
}

func (s *stubContainers) ContainerByPID(pid int) (string, bool) {
	if pid == 4242 {
		return "cid-ns", true
	}
	return "", false
}
func (*stubContainers) AddNetworkInterface(string, netring.RingFDs, *hostedpb.NetworkInterface) error {
	return nil
}
func (*stubContainers) RemoveNetworkInterface(string, string) error    { return nil }
func (*stubContainers) AddRoute(string, *hostedpb.Route) error         { return nil }
func (*stubContainers) RemoveRoute(string, *hostedpb.Route) error      { return nil }
func (*stubContainers) Redirect(string, string, string, string) error  { return nil }
func (*stubContainers) Stats(string) (*hostedpb.ContainerStats, error) { return nil, nil }
func (s *stubContainers) Connect(ctx context.Context, _, _, _ string) (int, error) {
	s.connectCtx = ctx
	return -1, s.connectError
}
func (s *stubContainers) Unredirect(containerID, network, guestAddress string) error {
	s.unredirects = append(s.unredirects, [3]string{containerID, network, guestAddress})
	return nil
}

func TestNamespaceDialContextAndUnredirect(t *testing.T) {
	stub := &stubContainers{connectError: context.DeadlineExceeded}
	h, err := New(stub)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(h.Close)

	ns, err := h.Namespace("/proc/4242/ns/net")
	if err != nil {
		t.Fatalf("Namespace: %v", err)
	}
	dialCtx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if _, err := ns.DialContext(dialCtx, "udp", "8.8.8.8:53"); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("DialContext err = %v, want DeadlineExceeded", err)
	}
	if stub.connectCtx != dialCtx {
		t.Fatalf("DialContext did not forward caller context to Containers.Connect")
	}

	from := netip.MustParseAddrPort("127.0.0.11:53")
	if err := ns.Unredirect("udp", from); err != nil {
		t.Fatalf("Unredirect: %v", err)
	}
	want := [3]string{"cid-ns", "udp", "127.0.0.11:53"}
	if len(stub.unredirects) != 1 || stub.unredirects[0] != want {
		t.Fatalf("unredirects = %v, want [%v]", stub.unredirects, want)
	}
}
