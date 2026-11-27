package network

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"os"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/gateway"
	"github.com/containerd/log"
	"github.com/moby/moby/v2/daemon/libnetwork/portallocator"
	"github.com/moby/moby/v2/daemon/libnetwork/types"
	xipv4 "golang.org/x/net/ipv4"
	xipv6 "golang.org/x/net/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
)

const (
	// udpConnTrackTimeout is how long a UDP client stays mapped after its last
	// datagram, docker-proxy's DefaultConnTrackTimeout.
	udpConnTrackTimeout = 90 * time.Second
	maxDatagram         = 65535
)

// startProxy forwards a published port to the container through the engine's
// netstack, as docker-proxy does in the network namespace of the daemon: the
// container sees the bridge's address as the client. The proxy takes over
// socket, which the port allocator bound on Android with a filter that drops
// everything until the proxy starts, and the returned function stops it,
// resetting its connections.
func (h *Host) startProxy(binding types.PortBinding, socket *os.File) (func() error, error) {
	defer func() { _ = socket.Close() }() // The listener has its own descriptor.
	if err := portallocator.DetachSocketFilter(socket); err != nil {
		return nil, fmt.Errorf("bridge: detaching the filter of %v: %w", binding, err)
	}
	ip, _ := netip.AddrFromSlice(binding.IP)
	target := tcpip.FullAddress{Addr: tcpip.AddrFromSlice(ip.Unmap().AsSlice()), Port: binding.Port}
	ctx, cancel := context.WithCancel(h.ctx)
	var proxies sync.WaitGroup
	switch binding.Proto {
	case types.TCP:
		listener, err := net.FileListener(socket)
		if err != nil {
			cancel()
			return nil, err
		}
		context.AfterFunc(ctx, func() { _ = listener.Close() })
		proxies.Go(func() { h.acceptTCP(ctx, &proxies, listener.(*net.TCPListener), target) })
	case types.UDP:
		conn, err := net.FilePacketConn(socket)
		if err != nil {
			cancel()
			return nil, err
		}
		context.AfterFunc(ctx, func() { _ = conn.Close() })
		p := &udpProxy{host: h, conn: conn.(*net.UDPConn), target: target, clients: make(map[netip.AddrPort]*udpClient)}
		proxies.Go(func() { p.serve(&proxies, binding.HostIP.To4() != nil) })
	default:
		cancel()
		return nil, types.NotImplementedErrorf("bridge: publishing %s ports is not supported", binding.Proto)
	}
	return func() error {
		cancel()
		proxies.Wait()
		return nil
	}, nil
}

func (h *Host) acceptTCP(ctx context.Context, proxies *sync.WaitGroup, listener *net.TCPListener, target tcpip.FullAddress) {
	var backoff time.Duration
	for {
		client, err := listener.AcceptTCP()
		if errors.Is(err, net.ErrClosed) {
			return
		}
		if err != nil {
			// Errors such as running out of descriptors recur at once, so back
			// off as net/http does instead of stopping as docker-proxy does.
			backoff = min(max(2*backoff, 5*time.Millisecond), time.Second)
			log.G(ctx).WithError(err).Warnf("bridge: accepting on %v", listener.Addr())
			time.Sleep(backoff)
			continue
		}
		backoff = 0
		proxies.Go(func() { h.relayTCP(ctx, client, target) })
	}
}

func (h *Host) relayTCP(ctx context.Context, client *net.TCPConn, target tcpip.FullAddress) {
	container, endpoint, err := gateway.DialTCP(ctx, h.stack, target)
	if err != nil {
		// The client sees a reset, as from a host with the port closed.
		_ = client.SetLinger(0)
		_ = client.Close()
		log.G(ctx).WithError(err).Debugf("bridge: connecting to %v:%d", target.Addr, target.Port)
		return
	}
	if err := gateway.Relay(ctx, client, container, endpoint); err != nil {
		log.G(ctx).WithError(err).Debugf("bridge: relaying to %v:%d", target.Addr, target.Port)
	}
}

// udpProxy is docker-proxy's UDP proxy: each client address has its own UDP
// endpoint to the container, and the replies leave from the address that the
// client sent to.
type udpProxy struct {
	host   *Host
	conn   *net.UDPConn
	target tcpip.FullAddress

	mu      sync.Mutex
	clients map[netip.AddrPort]*udpClient
}

type udpClient struct {
	address netip.AddrPort
	conn    *gonet.UDPConn
	// source is the control message that sends a reply from the address that
	// the client sent to.
	source    []byte
	lastWrite atomic.Int64 // in Unix nanoseconds
}

func (p *udpProxy) serve(proxies *sync.WaitGroup, v4 bool) {
	defer p.closeAll()
	buf := make([]byte, maxDatagram)
	oob := xipv6.NewControlMessage(xipv6.FlagDst)
	if v4 {
		oob = xipv4.NewControlMessage(xipv4.FlagDst)
	}
	for {
		n, oobn, _, from, err := p.conn.ReadMsgUDPAddrPort(buf, oob)
		if err != nil {
			// An unconnected UDP socket fails only when it is closed.
			if !errors.Is(err, net.ErrClosed) {
				log.L.WithError(err).Warnf("bridge: published port %v stopped", p.conn.LocalAddr())
			}
			return
		}
		client := p.client(proxies, from, oob[:oobn], v4)
		if client == nil {
			continue
		}
		client.lastWrite.Store(time.Now().UnixNano())
		if _, err := client.conn.Write(buf[:n]); err != nil {
			log.L.WithError(err).Debugf("bridge: sending to %v:%d", p.target.Addr, p.target.Port)
		}
	}
}

func (p *udpProxy) client(proxies *sync.WaitGroup, from netip.AddrPort, oob []byte, v4 bool) *udpClient {
	p.mu.Lock()
	defer p.mu.Unlock()
	if client := p.clients[from]; client != nil {
		return client
	}
	protocol := ipv4.ProtocolNumber
	if p.target.Addr.Len() == net.IPv6len {
		protocol = ipv6.ProtocolNumber
	}
	conn, err := gonet.DialUDP(p.host.stack, nil, &p.target, protocol)
	if err != nil {
		log.L.WithError(err).Warnf("bridge: opening a UDP endpoint to %v:%d for %v", p.target.Addr, p.target.Port, from)
		return nil
	}
	client := &udpClient{address: from, conn: conn, source: replySource(oob, v4)}
	p.clients[from] = client
	proxies.Go(func() { p.reply(client) })
	return client
}

// replySource turns the destination of a datagram into the source of the
// replies. A socket bound to one address gets no destination, and the kernel
// picks that address.
func replySource(oob []byte, v4 bool) []byte {
	if v4 {
		var received xipv4.ControlMessage
		if received.Parse(oob) != nil || received.Dst == nil {
			return nil
		}
		return (&xipv4.ControlMessage{Src: received.Dst}).Marshal()
	}
	var received xipv6.ControlMessage
	if received.Parse(oob) != nil || received.Dst == nil {
		return nil
	}
	return (&xipv6.ControlMessage{Src: received.Dst}).Marshal()
}

// reply sends the replies of the container to the client until the client
// has sent nothing for udpConnTrackTimeout.
func (p *udpProxy) reply(client *udpClient) {
	defer p.remove(client)
	buf := make([]byte, maxDatagram)
	for {
		if client.conn.SetReadDeadline(time.Now().Add(udpConnTrackTimeout)) != nil {
			return
		}
		n, err := client.conn.Read(buf)
		var netErr net.Error
		if errors.As(err, &netErr) && netErr.Timeout() &&
			time.Since(time.Unix(0, client.lastWrite.Load())) < udpConnTrackTimeout {
			continue
		}
		if err != nil {
			return
		}
		if _, _, err := p.conn.WriteMsgUDPAddrPort(buf[:n], client.source, client.address); err != nil {
			log.L.WithError(err).Debugf("bridge: replying to %v", client.address)
		}
	}
}

func (p *udpProxy) remove(client *udpClient) {
	p.mu.Lock()
	if p.clients[client.address] == client {
		delete(p.clients, client.address)
	}
	p.mu.Unlock()
	_ = client.conn.Close() // Ends or wakes reply; nothing is pending.
}

func (p *udpProxy) closeAll() {
	p.mu.Lock()
	defer p.mu.Unlock()
	for address, client := range p.clients {
		delete(p.clients, address)
		_ = client.conn.Close() // Wakes reply.
	}
}
