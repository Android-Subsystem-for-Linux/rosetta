package network

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"os"
	"sync"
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

// udpConnTrackTimeout is how long a UDP client stays mapped after its last
// datagram, docker-proxy's DefaultConnTrackTimeout.
const udpConnTrackTimeout = 90 * time.Second

// sourcedConn carries the reply source control message for a UDP client.
type sourcedConn struct {
	net.Conn
	source []byte
}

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
	target := tcpip.FullAddress{Addr: ip.Unmap(), Port: binding.Port}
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
		if !h.spawnProxy(&proxies, func() {
			gateway.ServeTCP(ctx, listener, func(conn net.Conn) {
				client := conn.(*net.TCPConn)
				if !h.spawnProxy(&proxies, func() { h.relayTCP(ctx, client, target) }) {
					_ = client.Close()
				}
			})
		}) {
			cancel()
			_ = listener.Close()
			return nil, context.Canceled
		}
	case types.UDP:
		conn, err := net.FilePacketConn(socket)
		if err != nil {
			cancel()
			return nil, err
		}
		context.AfterFunc(ctx, func() { _ = conn.Close() })
		udpConn := conn.(*net.UDPConn)
		forward := h.newUDPProxy(udpConn, target, binding.HostIP.To4() != nil, &proxies)
		if !h.spawnProxy(&proxies, forward.Serve) {
			cancel()
			_ = conn.Close()
			return nil, context.Canceled
		}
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

func (h *Host) newUDPProxy(conn *net.UDPConn, target tcpip.FullAddress, v4 bool, proxies *sync.WaitGroup) *gateway.UDPForwarder {
	oob := xipv6.NewControlMessage(xipv6.FlagDst)
	if v4 {
		oob = xipv4.NewControlMessage(xipv4.FlagDst)
	}
	// lastOOB is written by Read and consumed by Dial on the single Serve goroutine.
	var lastOOB []byte
	return gateway.NewUDPForwarder(gateway.UDPForwarderConfig{
		IdleTimeout: udpConnTrackTimeout,
		Spawn:       func(fn func()) bool { return h.spawnProxy(proxies, fn) },
		Read: func(buf []byte) (int, netip.AddrPort, error) {
			n, oobn, _, from, err := conn.ReadMsgUDPAddrPort(buf, oob)
			if err != nil {
				// An unconnected UDP socket fails only when it is closed.
				if !errors.Is(err, net.ErrClosed) {
					log.L.WithError(err).Warnf("bridge: published port %v stopped", conn.LocalAddr())
				}
				return 0, netip.AddrPort{}, err
			}
			lastOOB = oob[:oobn]
			return n, from, nil
		},
		Write: func(buf []byte, key netip.AddrPort, peer net.Conn) {
			if _, _, err := conn.WriteMsgUDPAddrPort(buf, peer.(*sourcedConn).source, key); err != nil {
				log.L.WithError(err).Debugf("bridge: replying to %v", key)
			}
		},
		Dial: func(from netip.AddrPort) (net.Conn, error) {
			protocol := ipv4.ProtocolNumber
			if target.Addr.Is6() {
				protocol = ipv6.ProtocolNumber
			}
			peer, err := gonet.DialUDP(h.stack, nil, &target, protocol)
			if err != nil {
				log.L.WithError(err).Warnf("bridge: opening a UDP endpoint to %v:%d for %v", target.Addr, target.Port, from)
				return nil, err
			}
			return &sourcedConn{Conn: peer, source: replySource(lastOOB, v4)}, nil
		},
		OnSend: func(err error) {
			log.L.WithError(err).Debugf("bridge: sending to %v:%d", target.Addr, target.Port)
		},
	})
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
