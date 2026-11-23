package network

import (
	"context"
	"net"
	"strconv"
	"testing"
	"time"

	"github.com/moby/moby/v2/daemon/libnetwork/portmapperapi"
	"github.com/moby/moby/v2/daemon/libnetwork/portmappers/nat"
	"github.com/moby/moby/v2/daemon/libnetwork/types"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
)

func TestPublishedPortsReachTheContainer(t *testing.T) {
	h := newHost(t)
	addBridge(t, h, "br0", "172.20.0.1/16", false)
	g := join(t, h, "br0", "veth-a", "172.20.0.2/16", "172.20.0.1")
	d := &driver{host: h, mapper: nat.NewPortMapper(nat.Config{})}

	listener, err := gonet.ListenTCP(g.stack, tcpip.FullAddress{Addr: g.address, Port: 80}, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = listener.Close() })
	clients := make(chan string, 1)
	go func() {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		defer func() { _ = conn.Close() }()
		clients <- conn.RemoteAddr().(*net.TCPAddr).IP.String()
		buffer := make([]byte, 16)
		n, _ := conn.Read(buffer)
		_, _ = conn.Write(buffer[:n])
	}()
	echo, err := gonet.DialUDP(g.stack, &tcpip.FullAddress{Addr: g.address, Port: 53}, nil, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = echo.Close() })
	go func() {
		buffer := make([]byte, 16)
		n, from, err := echo.ReadFrom(buffer)
		if err == nil {
			_, _ = echo.WriteTo(buffer[:n], from)
		}
	}()

	loopback := net.IPv4(127, 0, 0, 1).To4()
	container := net.IP(g.address.AsSlice())
	published, err := d.publish(context.Background(), []portmapperapi.PortBindingReq{
		{PortBinding: types.PortBinding{Proto: types.TCP, IP: container, Port: 80, HostIP: loopback}},
		{PortBinding: types.PortBinding{Proto: types.UDP, IP: container, Port: 53, HostIP: loopback}},
	})
	if err != nil {
		t.Fatal(err)
	}
	address := func(i int) string {
		return net.JoinHostPort("127.0.0.1", strconv.Itoa(int(published[i].HostPort)))
	}

	conn, err := net.DialTimeout("tcp", address(0), 5*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	if got := exchange(t, conn); got != "ping" {
		t.Fatalf("TCP reply %q", got)
	}
	if client := <-clients; client != "172.20.0.1" {
		t.Fatalf("the container saw client %s, not the bridge", client)
	}
	conn, err = net.Dial("udp", address(1))
	if err != nil {
		t.Fatal(err)
	}
	if got := exchange(t, conn); got != "ping" {
		t.Fatalf("UDP reply %q", got)
	}

	if err := d.unmap(context.Background(), published); err != nil {
		t.Fatal(err)
	}
	if conn, err := net.Dial("tcp", address(0)); err == nil {
		_ = conn.Close()
		t.Fatal("a withdrawn port still accepts connections")
	}
	held, err := net.Listen("tcp", address(0))
	if err != nil {
		t.Fatalf("a withdrawn port is still held: %v", err)
	}
	_ = held.Close()
}

// exchange sends "ping" on conn and returns the reply.
func exchange(t *testing.T, conn net.Conn) string {
	t.Helper()
	defer func() { _ = conn.Close() }()
	_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
	if _, err := conn.Write([]byte("ping")); err != nil {
		t.Fatal(err)
	}
	buffer := make([]byte, 16)
	n, err := conn.Read(buffer)
	if err != nil {
		t.Fatal(err)
	}
	return string(buffer[:n])
}
