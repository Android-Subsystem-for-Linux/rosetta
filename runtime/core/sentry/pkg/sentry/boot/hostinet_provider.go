//go:build linux || android

package boot

import (
	"encoding/binary"
	"errors"
	"maps"
	"net/netip"
	"slices"
	"sync"
	"syscall"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/socket/hostinet"
)

// hostIfSnapshotTTL 把单次 ip addr / RTM_GETADDR 中连续触发的 Interfaces、
// InterfaceAddrs 与 InterfaceIDs 合并到同一份快照，既避免重复系统调用，又保证
// 接口索引完全一致。
const hostIfSnapshotTTL = 500 * time.Millisecond

type hostInterfaceProvider struct {
	mu      sync.Mutex
	expires time.Time
	ifs     map[int32]inet.Interface
	addrs   map[int32][]inet.InterfaceAddr
	routes  []inet.Route
}

func newHostInterfaceProvider() *hostInterfaceProvider {
	return &hostInterfaceProvider{}
}

func (p *hostInterfaceProvider) Interfaces() (map[int32]inet.Interface, error) {
	ifs, _, _ := p.snapshot()
	return maps.Clone(ifs), nil
}

func (p *hostInterfaceProvider) InterfaceAddrs() (map[int32][]inet.InterfaceAddr, error) {
	_, addrs, _ := p.snapshot()
	out := make(map[int32][]inet.InterfaceAddr, len(addrs))
	for id, list := range addrs {
		out[id] = slices.Clone(list)
	}
	return out, nil
}

func (p *hostInterfaceProvider) Routes() ([]inet.Route, error) {
	_, _, routes := p.snapshot()
	return slices.Clone(routes), nil
}

func (p *hostInterfaceProvider) snapshot() (map[int32]inet.Interface, map[int32][]inet.InterfaceAddr, []inet.Route) {
	p.mu.Lock()
	defer p.mu.Unlock()
	now := time.Now()
	if p.ifs != nil && now.Before(p.expires) {
		return p.ifs, p.addrs, p.routes
	}
	ifs, addrs, err := queryHostIfAddrs()
	if err != nil {
		log.Warningf("boot: 枚举宿主网卡失败，回退仅暴露 lo: %v", err)
		ifs, addrs = fallbackLoopbackOnly()
	} else if len(ifs) == 0 {
		ifs, addrs = fallbackLoopbackOnly()
	}
	routes, err := queryHostRoutesUnbound()
	if err != nil {
		routes = synthesizeRoutes(ifs, addrs)
	}
	p.ifs = ifs
	p.addrs = addrs
	p.routes = routes
	p.expires = now.Add(hostIfSnapshotTTL)
	return p.ifs, p.addrs, p.routes
}

func fallbackLoopbackOnly() (map[int32]inet.Interface, map[int32][]inet.InterfaceAddr) {
	ifs := map[int32]inet.Interface{
		1: {
			DeviceType: unix.ARPHRD_LOOPBACK,
			Flags:      unix.IFF_UP | unix.IFF_LOOPBACK | unix.IFF_RUNNING,
			Name:       "lo",
			Addr:       make([]byte, 6),
			MTU:        65536,
		},
	}
	addrs := map[int32][]inet.InterfaceAddr{
		1: {
			{Family: unix.AF_INET, PrefixLen: 8, Addr: []byte{127, 0, 0, 1}},
			{Family: unix.AF_INET6, PrefixLen: 128, Addr: netip.MustParseAddr("::1").AsSlice()},
		},
	}
	return ifs, addrs
}

// queryHostRoutesUnbound 不调用 bind(AF_NETLINK)（Android 11+ SELinux 禁止），
// 直接在未绑定 NETLINK_ROUTE socket 上发送 RTM_GETROUTE dump 请求。
func queryHostRoutesUnbound() ([]inet.Route, error) {
	fd, err := unix.Socket(unix.AF_NETLINK, unix.SOCK_DGRAM|unix.SOCK_CLOEXEC, unix.NETLINK_ROUTE)
	if err != nil {
		return nil, err
	}
	defer func() { _ = unix.Close(fd) }()

	// struct { nlmsghdr (16B); rtgenmsg (1B + 3B pad) } = 20B
	req := make([]byte, unix.NLMSG_HDRLEN+4)
	binary.NativeEndian.PutUint32(req[0:4], uint32(len(req)))
	binary.NativeEndian.PutUint16(req[4:6], unix.RTM_GETROUTE)
	binary.NativeEndian.PutUint16(req[6:8], unix.NLM_F_REQUEST|unix.NLM_F_DUMP)
	binary.NativeEndian.PutUint32(req[8:12], 1)
	req[unix.NLMSG_HDRLEN] = unix.AF_UNSPEC
	if err := unix.Sendto(fd, req, 0, &unix.SockaddrNetlink{Family: unix.AF_NETLINK}); err != nil {
		return nil, err
	}

	var all []syscall.NetlinkMessage
	buf := make([]byte, 32*1024)
	for {
		n, _, err := unix.Recvfrom(fd, buf, 0)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return nil, err
		}
		// ParseNetlinkMessage aliases the input slice; copy each datagram so
		// subsequent Recvfrom calls (including the trailing NLMSG_DONE) never
		// overwrite previously accumulated route payloads.
		chunk := append([]byte(nil), buf[:n]...)
		msgs, err := syscall.ParseNetlinkMessage(chunk)
		if err != nil {
			return nil, err
		}
		done := false
		for _, m := range msgs {
			switch m.Header.Type {
			case unix.NLMSG_DONE:
				done = true
			case unix.NLMSG_ERROR:
				if len(m.Data) >= 4 {
					code := int32(binary.NativeEndian.Uint32(m.Data[:4]))
					if code != 0 {
						return nil, unix.Errno(-code)
					}
				}
				done = true
			default:
				all = append(all, m)
			}
		}
		if done {
			break
		}
	}
	return hostinet.ExtractRoutes(all)
}

// synthesizeRoutes 在 RTM_GETROUTE 受 SELinux 限制时，按已发现接口合成直连网段
// 与默认路由，仅用于 guest 内 ip route 查询（实际转发由 Android 内核完成）。
func synthesizeRoutes(ifs map[int32]inet.Interface, addrs map[int32][]inet.InterfaceAddr) []inet.Route {
	var routes []inet.Route
	hasDefaultV4, hasDefaultV6 := false, false
	for _, idx := range slices.Sorted(maps.Keys(ifs)) {
		iface := ifs[idx]
		if iface.Flags&unix.IFF_UP == 0 {
			continue
		}
		isLoopback := iface.Flags&unix.IFF_LOOPBACK != 0
		for _, a := range addrs[idx] {
			ip, ok := netip.AddrFromSlice(a.Addr)
			if !ok {
				continue
			}
			prefix := netip.PrefixFrom(ip, int(a.PrefixLen)).Masked()
			routes = append(routes, inet.Route{
				Family:          a.Family,
				DstLen:          a.PrefixLen,
				Table:           unix.RT_TABLE_MAIN,
				Protocol:        unix.RTPROT_KERNEL,
				Scope:           unix.RT_SCOPE_LINK,
				Type:            unix.RTN_UNICAST,
				DstAddr:         prefix.Addr().AsSlice(),
				SrcAddr:         a.Addr,
				OutputInterface: idx,
			})
			if isLoopback || ip.IsLinkLocalUnicast() || ip.IsLoopback() {
				continue
			}
			if a.Family == unix.AF_INET && !hasDefaultV4 {
				hasDefaultV4 = true
				routes = append(routes, inet.Route{
					Family:          unix.AF_INET,
					Table:           unix.RT_TABLE_MAIN,
					Protocol:        unix.RTPROT_BOOT,
					Scope:           unix.RT_SCOPE_UNIVERSE,
					Type:            unix.RTN_UNICAST,
					OutputInterface: idx,
				})
			} else if a.Family == unix.AF_INET6 && !hasDefaultV6 {
				hasDefaultV6 = true
				routes = append(routes, inet.Route{
					Family:          unix.AF_INET6,
					Table:           unix.RT_TABLE_MAIN,
					Protocol:        unix.RTPROT_BOOT,
					Scope:           unix.RT_SCOPE_UNIVERSE,
					Type:            unix.RTN_UNICAST,
					OutputInterface: idx,
				})
			}
		}
	}
	return routes
}
