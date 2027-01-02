package network

import (
	"context"
	"fmt"
	"net"
	"net/netip"
	"os"
	"strconv"
	"strings"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/netring"
	"github.com/moby/moby/v2/daemon/libnetwork/osl"
	"github.com/moby/moby/v2/daemon/libnetwork/types"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
)

// Containers changes the network stacks of containers: the initial network
// namespaces of their Sentries, which ISentry configures.
type Containers interface {
	// ContainerByPID returns the ASL container whose Sentry has pid.
	ContainerByPID(pid int) (string, bool)
	// AddNetworkInterface adds an interface on fds, which the callee owns.
	AddNetworkInterface(containerID string, fds netring.RingFDs, config *hostedpb.NetworkInterface) error
	RemoveNetworkInterface(containerID, name string) error
	AddRoute(containerID string, route *hostedpb.Route) error
	RemoveRoute(containerID string, route *hostedpb.Route) error
	// Connect connects from the namespace and returns a socket FD that the
	// caller owns: a stream for tcp, SOCK_SEQPACKET for udp.
	Connect(ctx context.Context, containerID, network, address string) (int, error)
	Redirect(containerID, network, guestAddress, hostAddress string) error
	Unredirect(containerID, network, guestAddress string) error
	// Stats samples the container, including the counters of its
	// interfaces.
	Stats(containerID string) (*hostedpb.ContainerStats, error)
}

// ParseProcNamespacePID parses the positive uint32 PID from /proc/<pid>/ns/<kind>.
func ParseProcNamespacePID(path, kind string) (uint32, bool) {
	raw, ok := strings.CutPrefix(path, "/proc/")
	if !ok {
		return 0, false
	}
	raw, ok = strings.CutSuffix(raw, "/ns/"+kind)
	if !ok {
		return 0, false
	}
	pid, err := strconv.ParseUint(raw, 10, 32)
	if err != nil || pid == 0 {
		return 0, false
	}
	return uint32(pid), true
}

// Namespace implements osl.Network. libnetwork names the network namespace
// of a task by /proc/<pid>/ns/net of its process, which for an ASL
// container is its Sentry.
func (h *Host) Namespace(path string) (osl.NetworkNamespace, error) {
	pid, ok := ParseProcNamespacePID(path, "net")
	if !ok {
		return nil, fmt.Errorf("network: %q is not the network namespace of a process", path)
	}
	container, ok := h.containers.ContainerByPID(int(pid))
	if !ok {
		return nil, fmt.Errorf("network: no container has its Sentry at PID %d: %w", pid, unix.ESRCH)
	}
	return &namespace{host: h, container: container}, nil
}

// dialTimeout bounds a TCP dial from the engine's network, as the Sentry
// bounds one from a container.
const dialTimeout = 5 * time.Second

// DialContext implements osl.Network: container bridge addresses and gateway DNS
// (10.0.2.3 / fd00::3) dial on the engine's gateway stack; external addresses
// (such as custom --dns servers) dial directly via Android host sockets.
func (h *Host) DialContext(ctx context.Context, network, address string) (net.Conn, error) {
	return h.dialWithBinding(ctx, network, address, gateway.NetworkBinding{})
}

func (h *Host) dialForContainer(ctx context.Context, containerID, network, address string) (net.Conn, error) {
	return h.dialWithBinding(ctx, network, address, h.containerBinding(containerID))
}

func (h *Host) dialContext(ctx context.Context) (context.Context, context.CancelFunc) {
	dialCtx, cancel := context.WithTimeout(ctx, dialTimeout)
	stop := context.AfterFunc(h.ctx, cancel)
	return dialCtx, func() {
		stop()
		cancel()
	}
}

func (h *Host) dialWithBinding(ctx context.Context, network, address string, binding gateway.NetworkBinding) (net.Conn, error) {
	if ctx == nil {
		ctx = h.ctx
	}
	if err := ctx.Err(); err != nil {
		return nil, fmt.Errorf("network: dialing %s %s: %w", network, address, err)
	}
	if err := h.ctx.Err(); err != nil {
		return nil, fmt.Errorf("network: dialing %s %s: %w", network, address, err)
	}
	remote, err := netip.ParseAddrPort(address)
	if err != nil {
		return nil, fmt.Errorf("network: dialing %s: %w", address, err)
	}
	ip := remote.Addr().Unmap()
	if (ip == gateway.DNSv4 || ip == gateway.DNSv6) && remote.Port() == 53 {
		if network != "tcp" && network != "udp" {
			return nil, fmt.Errorf("network: dialing %s %s: %w", network, address, unix.EPROTONOSUPPORT)
		}
		client, server := net.Pipe()
		h.gateway.ServeDNSConn(server, network == "udp", binding)
		return client, nil
	}
	if !h.policy.Load().isStackTarget(ip) {
		if network != "tcp" && network != "udp" {
			return nil, fmt.Errorf("network: dialing %s %s: %w", network, address, unix.EPROTONOSUPPORT)
		}
		var dialer net.Dialer
		if binding.Pinned && !ip.IsLoopback() && !ip.IsUnspecified() {
			if binding.Handle == 0 {
				return nil, fmt.Errorf("network: dialing %s %s: %w", network, address, unix.ENETUNREACH)
			}
			dialer.Control = binding.DialControl()
		}
		dialCtx, cancel := h.dialContext(ctx)
		defer cancel()
		conn, err := dialer.DialContext(dialCtx, network, address)
		if err != nil {
			return nil, fmt.Errorf("network: dialing %s %s: %w", network, address, err)
		}
		return conn, nil
	}
	target := tcpip.FullAddress{Addr: ip, Port: remote.Port()}
	switch network {
	case "tcp":
		dialCtx, cancel := h.dialContext(ctx)
		defer cancel()
		conn, _, err := gateway.DialTCP(dialCtx, h.stack, target)
		if err != nil {
			return nil, fmt.Errorf("network: dialing tcp %s: %w", address, err)
		}
		return conn, nil
	case "udp":
		protocol := ipv4.ProtocolNumber
		if ip.Is6() {
			protocol = ipv6.ProtocolNumber
		}
		conn, err := gonet.DialUDP(h.stack, nil, &target, protocol)
		if err != nil {
			return nil, fmt.Errorf("network: dialing udp %s: %w", address, err)
		}
		return conn, nil
	}
	return nil, fmt.Errorf("network: dialing %s %s: %w", network, address, unix.EPROTONOSUPPORT)
}

// namespace is the initial network namespace of a container.
type namespace struct {
	host      *Host
	container string
}

func (n *namespace) AddInterface(srcName, dstName string, mac net.HardwareAddr, addresses []*net.IPNet) error {
	fds, mtu, err := n.host.peerLink(srcName)
	if err != nil {
		return err
	}
	config := &hostedpb.NetworkInterface{Name: dstName, Mac: mac, Mtu: mtu}
	addrs := make([]netip.Addr, 0, len(addresses))
	for _, address := range addresses {
		config.Addresses = append(config.Addresses, address.String())
		if ip, ok := netip.AddrFromSlice(address.IP); ok {
			addrs = append(addrs, ip.Unmap())
		}
	}
	n.host.recordContainerInterface(n.container, dstName, addrs)
	if err := n.host.containers.AddNetworkInterface(n.container, fds, config); err != nil {
		n.host.removeContainerInterface(n.container, dstName)
		return err
	}
	return nil
}

func (n *namespace) RemoveInterface(dstName string) error {
	err := n.host.containers.RemoveNetworkInterface(n.container, dstName)
	n.host.removeContainerInterface(n.container, dstName)
	return err
}

func (n *namespace) AddRoute(destination *net.IPNet, gateway net.IP, dstName string) error {
	return n.host.containers.AddRoute(n.container, route(destination, gateway, dstName))
}

func (n *namespace) RemoveRoute(destination *net.IPNet, gateway net.IP, dstName string) error {
	return n.host.containers.RemoveRoute(n.container, route(destination, gateway, dstName))
}

func (n *namespace) Redirect(network string, from, to netip.AddrPort) error {
	return n.host.containers.Redirect(n.container, network, from.String(), to.String())
}

func (n *namespace) Unredirect(network string, from netip.AddrPort) error {
	return n.host.containers.Unredirect(n.container, network, from.String())
}

// DialContext returns the Sentry's socket as the connection: a SOCK_SEQPACKET
// socket for udp keeps one datagram per message, as a UDP socket does.
func (n *namespace) DialContext(ctx context.Context, network, address string) (net.Conn, error) {
	fd, err := n.host.containers.Connect(ctx, n.container, network, address)
	if err != nil {
		return nil, err
	}
	file := os.NewFile(uintptr(fd), network+" "+address)
	defer func() { _ = file.Close() }() // The connection has its own descriptor.
	return net.FileConn(file)
}

func (n *namespace) DialHostContext(ctx context.Context, network, address string) (net.Conn, error) {
	return n.host.dialForContainer(ctx, n.container, network, address)
}

// Statistics returns the counters that the Sentry keeps for the interface.
// gVisor counts no receive or transmit errors or drops per interface.
func (n *namespace) Statistics(dstName string) (*types.InterfaceStatistics, error) {
	stats, err := n.host.containers.Stats(n.container)
	if err != nil {
		return nil, err
	}
	for _, nic := range stats.GetNetworkInterfaces() {
		if nic.GetName() == dstName {
			return &types.InterfaceStatistics{
				RxBytes: nic.GetRxBytes(), RxPackets: nic.GetRxPackets(),
				TxBytes: nic.GetTxBytes(), TxPackets: nic.GetTxPackets(),
			}, nil
		}
	}
	return nil, fmt.Errorf("network: container %s has no interface %s: %w", n.container, dstName, unix.ENODEV)
}

func route(destination *net.IPNet, gateway net.IP, dstName string) *hostedpb.Route {
	r := &hostedpb.Route{Destination: destination.String(), Interface: dstName}
	if gateway != nil {
		r.Gateway = gateway.String()
	}
	return r
}
