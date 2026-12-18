//go:build linux || android

package gateway

import (
	"context"
	"encoding/binary"
	"fmt"
	"io"
	"net"
	"net/netip"
	"sync"

	"golang.org/x/sys/unix"
)

const dnsPort = 53

var (
	sentinelV4Gateway = [4]byte{10, 0, 2, 3}
	sentinelV4Local   = [4]byte{127, 0, 0, 53}
	sentinelV6Gateway = netip.MustParseAddr("fd00::3").As16()
	loopbackV4        = [4]byte{127, 0, 0, 1}
	loopbackV6        = netip.MustParseAddr("::1").As16()
)

type localDNSBinding struct {
	sentinel4 [4]byte
	sentinel6 [16]byte
	isV6      bool
	udpPort   uint16
	tcpPort   uint16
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

	mu     sync.Mutex
	closed bool
	tasks  sync.WaitGroup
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
	v4Sentinels := [][4]byte{sentinelV4Gateway, sentinelV4Local}
	for _, sentinel := range v4Sentinels {
		b, err := l.bindLoopback("udp4", "tcp4", "127.0.0.1:0")
		if err != nil {
			l.Close()
			return nil, fmt.Errorf("gateway: 本地 IPv4 DNS 代理: %w", err)
		}
		b.sentinel4 = sentinel
		l.bindings = append(l.bindings, b)
	}
	if b, err := l.bindLoopback("udp6", "tcp6", "[::1]:0"); err == nil {
		b.sentinel6 = sentinelV6Gateway
		b.isV6 = true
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
	srv := dnsServer{ctx: l.ctx, slots: l.slots, spawn: l.spawn}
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
	switch family {
	case unix.AF_INET:
		return l.rewriteV4(stype, dst)
	case unix.AF_INET6:
		return l.rewriteV6(stype, dst)
	default:
		return nil, false
	}
}

// RestoreInbound 实现 hostinet.AddrRewriter：把本地 DNS 端口回包还原为哨兵 :53。
func (l *LocalDNS) RestoreInbound(family, stype int, src []byte) ([]byte, bool) {
	if l == nil || (stype != unix.SOCK_DGRAM && stype != unix.SOCK_STREAM) {
		return nil, false
	}
	switch family {
	case unix.AF_INET:
		return l.restoreV4(stype, src)
	case unix.AF_INET6:
		return l.restoreV6(stype, src)
	default:
		return nil, false
	}
}

func (l *LocalDNS) rewriteV4(stype int, dst []byte) ([]byte, bool) {
	if len(dst) < 16 || binary.NativeEndian.Uint16(dst[0:2]) != unix.AF_INET {
		return nil, false
	}
	if binary.BigEndian.Uint16(dst[2:4]) != dnsPort {
		return nil, false
	}
	ip := [4]byte(dst[4:8])
	for _, b := range l.bindings {
		if b.isV6 || b.sentinel4 != ip {
			continue
		}
		out := append([]byte(nil), dst[:16]...)
		binary.BigEndian.PutUint16(out[2:4], bindingPort(b, stype))
		copy(out[4:8], loopbackV4[:])
		return out, true
	}
	return nil, false
}

func (l *LocalDNS) rewriteV6(stype int, dst []byte) ([]byte, bool) {
	if len(dst) < 28 || binary.NativeEndian.Uint16(dst[0:2]) != unix.AF_INET6 {
		return nil, false
	}
	if binary.BigEndian.Uint16(dst[2:4]) != dnsPort {
		return nil, false
	}
	addr := netip.AddrFrom16([16]byte(dst[8:24]))
	if addr.Is4In6() {
		ip4 := addr.Unmap().As4()
		for _, b := range l.bindings {
			if b.isV6 || b.sentinel4 != ip4 {
				continue
			}
			out := append([]byte(nil), dst[:28]...)
			binary.BigEndian.PutUint16(out[2:4], bindingPort(b, stype))
			mapped := netip.AddrFrom4(loopbackV4).As16()
			copy(out[8:24], mapped[:])
			clear(out[24:28])
			return out, true
		}
		return nil, false
	}
	ip6 := addr.As16()
	for _, b := range l.bindings {
		if !b.isV6 || b.sentinel6 != ip6 {
			continue
		}
		out := append([]byte(nil), dst[:28]...)
		binary.BigEndian.PutUint16(out[2:4], bindingPort(b, stype))
		copy(out[8:24], loopbackV6[:])
		clear(out[24:28])
		return out, true
	}
	return nil, false
}

func (l *LocalDNS) restoreV4(stype int, src []byte) ([]byte, bool) {
	if len(src) < 16 || binary.NativeEndian.Uint16(src[0:2]) != unix.AF_INET {
		return nil, false
	}
	if [4]byte(src[4:8]) != loopbackV4 {
		return nil, false
	}
	port := binary.BigEndian.Uint16(src[2:4])
	for _, b := range l.bindings {
		if b.isV6 || bindingPort(b, stype) != port {
			continue
		}
		out := append([]byte(nil), src[:16]...)
		binary.BigEndian.PutUint16(out[2:4], dnsPort)
		copy(out[4:8], b.sentinel4[:])
		return out, true
	}
	return nil, false
}

func (l *LocalDNS) restoreV6(stype int, src []byte) ([]byte, bool) {
	if len(src) < 28 || binary.NativeEndian.Uint16(src[0:2]) != unix.AF_INET6 {
		return nil, false
	}
	port := binary.BigEndian.Uint16(src[2:4])
	addr := netip.AddrFrom16([16]byte(src[8:24]))
	if addr.Is4In6() {
		if addr.Unmap().As4() != loopbackV4 {
			return nil, false
		}
		for _, b := range l.bindings {
			if b.isV6 || bindingPort(b, stype) != port {
				continue
			}
			out := append([]byte(nil), src[:28]...)
			binary.BigEndian.PutUint16(out[2:4], dnsPort)
			mapped := netip.AddrFrom4(b.sentinel4).As16()
			copy(out[8:24], mapped[:])
			return out, true
		}
		return nil, false
	}
	if addr.As16() != loopbackV6 {
		return nil, false
	}
	for _, b := range l.bindings {
		if !b.isV6 || bindingPort(b, stype) != port {
			continue
		}
		out := append([]byte(nil), src[:28]...)
		binary.BigEndian.PutUint16(out[2:4], dnsPort)
		copy(out[8:24], b.sentinel6[:])
		return out, true
	}
	return nil, false
}

func bindingPort(b localDNSBinding, stype int) uint16 {
	if stype == unix.SOCK_STREAM {
		return b.tcpPort
	}
	return b.udpPort
}
