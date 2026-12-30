//go:build linux || android

package gateway

import (
	"encoding/binary"
	"net/netip"
	"sync"
	"sync/atomic"
	"syscall"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/multinetwork"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/atomicbitops"
)

// NetworkBinding 表示容器的 Android 多网络绑定状态。
// Pinned 为 false 表示使用系统默认路由；Pinned 为 true 且 Handle == 0 表示
// 所绑网络当前不可用（fail-closed）；Pinned 为 true 且 Handle != 0 表示绑定
// 到对应 Android Network.getNetworkHandle() 的网络。
type NetworkBinding struct {
	Pinned bool
	Handle uint64
}

// NetworkBindingFromHandle 将 Android/gobind 传入的签名句柄规整为 NetworkBinding。
func NetworkBindingFromHandle(pinned bool, handle int64) NetworkBinding {
	if !pinned {
		return NetworkBinding{}
	}
	return NetworkBinding{Pinned: true, Handle: uint64(handle)}
}

// BindSocketFD 按当前绑定状态约束宿主 socket fd；未绑定时无操作，断网时 fail-closed。
func (b NetworkBinding) BindSocketFD(fd int) error {
	if !b.Pinned {
		return nil
	}
	if b.Handle == 0 {
		return unix.ENETUNREACH
	}
	return multinetwork.SetSockNetwork(b.Handle, fd)
}

// DialControl 返回用于 net.Dialer.Control 的 socket 绑定回调；未绑定时返回 nil。
func (b NetworkBinding) DialControl() func(network, address string, raw syscall.RawConn) error {
	if !b.Pinned {
		return nil
	}
	return func(_, _ string, raw syscall.RawConn) error {
		var bindErr error
		if err := raw.Control(func(fd uintptr) {
			bindErr = b.BindSocketFD(int(fd))
		}); err != nil {
			return err
		}
		return bindErr
	}
}

// HostSocketBinder 实现 gVisor hostinet.SocketBinder，在 host 模式下按容器绑定状态
// 约束出站宿主 socket，并通过每 socket 的 boundNet 缓存避免稳态重复 fwmarkd IPC。
type HostSocketBinder struct {
	binding  atomic.Pointer[NetworkBinding]
	rebindMu sync.Mutex
	bindFD   func(handle uint64, fd int) error
}

// NewHostSocketBinder 创建一个初始为未绑定状态的 HostSocketBinder。
func NewHostSocketBinder() *HostSocketBinder {
	return &HostSocketBinder{}
}

// SetBinding 原子更新当前容器的网络绑定状态。
func (h *HostSocketBinder) SetBinding(b NetworkBinding) {
	if h == nil {
		return
	}
	if !b.Pinned {
		h.binding.Store(nil)
		return
	}
	cp := b
	h.binding.Store(&cp)
}

// Load 读取当前生效的网络绑定状态。
func (h *HostSocketBinder) Load() NetworkBinding {
	if h == nil {
		return NetworkBinding{}
	}
	if b := h.binding.Load(); b != nil {
		return *b
	}
	return NetworkBinding{}
}

// BindOutbound 在 hostinet 发起对外连接或发送前绑定宿主 socket：回环、未指定与
// connect(AF_UNSPEC) 直接放行，稳态命中已绑句柄时无锁零 IPC 返回，冷路径切换串行化。
func (h *HostSocketBinder) BindOutbound(family, fd int, dst []byte, isConnect bool, boundNet *atomicbitops.Uint64) error {
	if h == nil {
		return nil
	}
	addr, ok := parseOutboundTarget(dst, family, isConnect)
	if !ok || addr.IsLoopback() || addr.IsUnspecified() {
		return nil
	}
	b := h.Load()
	if !b.Pinned && boundNet.Load() == 0 {
		return nil
	}
	if b.Pinned && b.Handle != 0 && boundNet.Load() == b.Handle {
		return nil
	}
	return h.applyOutbound(fd, boundNet)
}

func (h *HostSocketBinder) applyOutbound(fd int, boundNet *atomicbitops.Uint64) error {
	h.rebindMu.Lock()
	defer h.rebindMu.Unlock()
	b := h.Load()
	bind := h.bindFD
	if bind == nil {
		bind = multinetwork.SetSockNetwork
	}
	if !b.Pinned {
		if boundNet.Load() != 0 {
			if err := bind(0, fd); err != nil {
				return err
			}
			boundNet.Store(0)
		}
		return nil
	}
	if b.Handle == 0 {
		boundNet.Store(0)
		return unix.ENETUNREACH
	}
	if boundNet.Load() == b.Handle {
		return nil
	}
	if err := bind(b.Handle, fd); err != nil {
		return err
	}
	boundNet.Store(b.Handle)
	return nil
}

func parseOutboundTarget(dst []byte, family int, isConnect bool) (netip.Addr, bool) {
	if isConnect && len(dst) >= 2 && binary.NativeEndian.Uint16(dst[0:2]) == unix.AF_UNSPEC {
		return netip.Addr{}, false
	}
	if addr, _, ok := parseSockaddrRaw(dst, family); ok {
		return addr, true
	}
	// Linux 允许双栈 AF_INET6 UDP socket 传 16 字节 sockaddr_in（sa_family=AF_INET），
	// 也允许 AF_INET udp_sendmsg 传 sa_family=AF_UNSPEC 并按 sin_addr 发送，均须照常绑定。
	if len(dst) >= 16 {
		saFamily := binary.NativeEndian.Uint16(dst[0:2])
		if (family == unix.AF_INET6 && saFamily == unix.AF_INET) ||
			(!isConnect && family == unix.AF_INET && saFamily == unix.AF_UNSPEC) {
			return netip.AddrFrom4([4]byte(dst[4:8])), true
		}
	}
	return netip.Addr{}, false
}
