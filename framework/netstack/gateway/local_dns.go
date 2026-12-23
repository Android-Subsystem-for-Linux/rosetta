//go:build linux || android

package gateway

import (
	"bytes"
	"context"
	"encoding/binary"
	"fmt"
	"io"
	"net"
	"net/netip"
	"sync"
	"sync/atomic"

	"golang.org/x/sys/unix"
)

const dnsPort = 53

var (
	sentinelV4Gateway = [4]byte{10, 0, 2, 3}
	sentinelV4Local   = [4]byte{127, 0, 0, 53}
	sentinelV6Gateway = netip.MustParseAddr("fd00::3").As16()
	loopbackV4        = [4]byte{127, 0, 0, 1}
	loopbackV6        = netip.MustParseAddr("::1").As16()
	loopbackV4Addr    = netip.AddrFrom4(loopbackV4)
	loopbackV6Addr    = netip.AddrFrom16(loopbackV6)
)

type localDNSBinding struct {
	sentinel netip.Addr
	udpPort  uint16
	tcpPort  uint16
}

// LocalDNS 在 Android 宿主回环非特权端口上运行与网关相同的 DNS 解析服务，并
// 实现 hostinet.AddrRewriter，将 guest 发往哨兵 :53 地址的查询透明重写到本地
// 端口，同时把回包源地址还原为哨兵地址。
type LocalDNS struct {
	ctx      context.Context
	cancel   context.CancelFunc
	slots    chan struct{}
	bindings []localDNSBinding
	closers  []io.Closer

	mu      sync.Mutex
	closed  bool
	tasks   sync.WaitGroup
	binding atomic.Pointer[NetworkBinding]
}

// SetNetworkBinding 更新本地 DNS 代理发往 Android netd 时使用的网络绑定。
func (l *LocalDNS) SetNetworkBinding(b NetworkBinding) {
	if l == nil {
		return
	}
	if !b.Pinned {
		l.binding.Store(nil)
		return
	}
	cp := b
	l.binding.Store(&cp)
}

func (l *LocalDNS) currentBinding(_ netip.Addr) NetworkBinding {
	if b := l.binding.Load(); b != nil {
		return *b
	}
	return NetworkBinding{}
}

// ServeLocalDNS 在 127.0.0.1:0（及可用时的 [::1]:0）上为 10.0.2.3、127.0.0.53
// 与 fd00::3 启动独立端口的 UDP/TCP 本地 DNS 代理。各哨兵使用不同本地端口，
// 以便无状态 1:1 还原回包源地址。
func ServeLocalDNS() (*LocalDNS, error) {
	ctx, cancel := context.WithCancel(context.Background())
	l := &LocalDNS{
		ctx:    ctx,
		cancel: cancel,
		slots:  make(chan struct{}, dnsConcurrency),
	}
	for _, sentinel := range [][4]byte{sentinelV4Gateway, sentinelV4Local} {
		b, err := l.bindLoopback("udp4", "tcp4", "127.0.0.1:0")
		if err != nil {
			l.Close()
			return nil, fmt.Errorf("gateway: 本地 IPv4 DNS 代理: %w", err)
		}
		b.sentinel = netip.AddrFrom4(sentinel)
		l.bindings = append(l.bindings, b)
	}
	if b, err := l.bindLoopback("udp6", "tcp6", "[::1]:0"); err == nil {
		b.sentinel = netip.AddrFrom16(sentinelV6Gateway)
		l.bindings = append(l.bindings, b)
	}
	return l, nil
}

func (l *LocalDNS) bindLoopback(udpNet, tcpNet, addr string) (localDNSBinding, error) {
	pc, err := net.ListenPacket(udpNet, addr)
	if err != nil {
		return localDNSBinding{}, err
	}
	ln, err := net.Listen(tcpNet, addr)
	if err != nil {
		_ = pc.Close()
		return localDNSBinding{}, err
	}
	udpAddr := pc.LocalAddr().(*net.UDPAddr).AddrPort()
	tcpAddr := ln.Addr().(*net.TCPAddr).AddrPort()
	l.closers = append(l.closers, pc, ln)
	srv := dnsServer{ctx: l.ctx, slots: l.slots, spawn: l.spawn, bindingFor: l.currentBinding}
	if !l.spawn(func() { srv.serveUDP(pc) }) || !l.spawn(func() { srv.serveTCP(ln) }) {
		return localDNSBinding{}, errClosing
	}
	return localDNSBinding{udpPort: udpAddr.Port(), tcpPort: tcpAddr.Port()}, nil
}

func (l *LocalDNS) spawn(fn func()) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.closed {
		return false
	}
	l.tasks.Go(fn)
	return true
}

// Close 停止全部本地 DNS 监听器并等待在途任务退出。
func (l *LocalDNS) Close() {
	if l == nil {
		return
	}
	l.mu.Lock()
	if l.closed {
		l.mu.Unlock()
		return
	}
	l.closed = true
	l.mu.Unlock()
	l.cancel()
	for _, c := range l.closers {
		_ = c.Close()
	}
	l.tasks.Wait()
}

// RewriteOutbound 实现 hostinet.AddrRewriter：把哨兵 :53 改写为同地址族的本地端口。
func (l *LocalDNS) RewriteOutbound(family, stype int, dst []byte) ([]byte, bool) {
	if l == nil || (stype != unix.SOCK_DGRAM && stype != unix.SOCK_STREAM) {
		return nil, false
	}
	addr, port, ok := parseSockaddrRaw(dst, family)
	if !ok || port != dnsPort {
		return nil, false
	}
	for _, b := range l.bindings {
		if b.sentinel != addr {
			continue
		}
		target := loopbackV4Addr
		if addr.Is6() {
			target = loopbackV6Addr
		}
		return patchSockaddr(dst, family, target, bindingPort(b, stype), true), true
	}
	return nil, false
}

// RestoreInbound 实现 hostinet.AddrRewriter：把本地 DNS 端口回包还原为哨兵 :53。
func (l *LocalDNS) RestoreInbound(family, stype int, src []byte) ([]byte, bool) {
	if l == nil || (stype != unix.SOCK_DGRAM && stype != unix.SOCK_STREAM) {
		return nil, false
	}
	addr, port, ok := parseSockaddrRaw(src, family)
	if !ok {
		return nil, false
	}
	expectedLoopback := loopbackV4Addr
	if addr.Is6() {
		expectedLoopback = loopbackV6Addr
	}
	if addr != expectedLoopback {
		return nil, false
	}
	for _, b := range l.bindings {
		if b.sentinel.Is6() == addr.Is6() && bindingPort(b, stype) == port {
			return patchSockaddr(src, family, b.sentinel, dnsPort, false), true
		}
	}
	return nil, false
}

func parseSockaddrRaw(raw []byte, family int) (netip.Addr, uint16, bool) {
	switch family {
	case unix.AF_INET:
		if len(raw) < 16 || binary.NativeEndian.Uint16(raw[0:2]) != unix.AF_INET {
			return netip.Addr{}, 0, false
		}
		return netip.AddrFrom4([4]byte(raw[4:8])), binary.BigEndian.Uint16(raw[2:4]), true
	case unix.AF_INET6:
		// Linux 接受 24 字节 SIN6_LEN_RFC2133（无 sin6_scope_id）与完整 28 字节 sockaddr_in6。
		if len(raw) < 24 || binary.NativeEndian.Uint16(raw[0:2]) != unix.AF_INET6 {
			return netip.Addr{}, 0, false
		}
		addr := netip.AddrFrom16([16]byte(raw[8:24]))
		if addr.Is4In6() {
			addr = addr.Unmap()
		}
		return addr, binary.BigEndian.Uint16(raw[2:4]), true
	default:
		return netip.Addr{}, 0, false
	}
}

func patchSockaddr(raw []byte, family int, ip netip.Addr, port uint16, clearScope bool) []byte {
	if family == unix.AF_INET {
		out := bytes.Clone(raw[:16])
		binary.BigEndian.PutUint16(out[2:4], port)
		a4 := ip.As4()
		copy(out[4:8], a4[:])
		return out
	}
	out := bytes.Clone(raw[:min(len(raw), 28)])
	binary.BigEndian.PutUint16(out[2:4], port)
	a16 := ip.As16()
	copy(out[8:24], a16[:])
	if clearScope && len(out) >= 28 {
		clear(out[24:28])
	}
	return out
}

func bindingPort(b localDNSBinding, stype int) uint16 {
	if stype == unix.SOCK_STREAM {
		return b.tcpPort
	}
	return b.udpPort
}
