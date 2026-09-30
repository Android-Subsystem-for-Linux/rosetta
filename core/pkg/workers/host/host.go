//go:build android && arm64

// Package host 把 gVisor 地址空间请求经 ISentrySession 接到 supervisor。
// 容量延迟学习:首个 attach 的实际容量成为本 sentry 的逻辑上限,
// 后续实例的容量不得低于它(拒绝并拆除)。
package host

import (
	"context"
	"errors"
	"fmt"
	"runtime"
	"sync"

	"github.com/LukeXeon/rosetta/core/pkg/workers/proxy"
)

// NativeThreadPoolSize 为每个执行进程准备独立的原生线程池。至少两个
// 线程可使一个客体线程在纯用户态自旋时，另一个线程仍能继续执行。
func NativeThreadPoolSize() int {
	count := runtime.NumCPU()
	if count < 2 {
		return 2
	}
	if count > 16 {
		return 16
	}
	return count
}

type Host struct {
	containerID string

	mu      sync.Mutex
	session proxy.SentrySessionProxy
	limit   uint64
}

// GoferSource 是一个文件服务挂载源(根或 bind;对齐 AIDL MountSpec)。
type GoferSource struct {
	Path     string `json:"path"`
	ReadOnly bool   `json:"readOnly"`
}

func New(containerID string, session proxy.SentrySessionProxy) (*Host, error) {
	if containerID == "" || session == nil {
		return nil, fmt.Errorf("host: 容器或 session 缺失")
	}
	return &Host{containerID: containerID, session: session}, nil
}

// SwapSession 换入新 session(supervisor 重启后的认养路径);
// 在途 Attach 取会话时快照,新旧会话不混用。
func (h *Host) SwapSession(session proxy.SentrySessionProxy) {
	h.mu.Lock()
	h.session = session
	h.mu.Unlock()
}

func (h *Host) sessionSnapshot() proxy.SentrySessionProxy {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.session
}

func (h *Host) Stop(ctx context.Context) error { return nil }

type Attachment struct {
	proxy   proxy.AddressSpaceProxy
	GuestLo uint64
	GuestHi uint64

	closeOnce sync.Once
	closeErr  error
}

func (a *Attachment) Close() error {
	a.closeOnce.Do(func() {
		a.closeErr = a.proxy.Detach()
	})
	return a.closeErr
}

// Check 兼容旧接口;executor 死亡经 linkToDeath 由 Kotlin 传导,
// 平台不需要主动探活。
func (a *Attachment) Check(ctx context.Context) error { return nil }

// Attach 交付 systrap 共享页和有序 FD 通道。首个实例的实际容量成为
// 逻辑上限(延迟学习,不再有 PrepareInitial 预拉);后续实例容量
// 须覆盖同一上限。
//
// 并发说明:AMS 进程创建是 fork 的主成本,prepareMu 曾把整段
// SpawnAddressSpace(=binder 往返 ~600ms)串行化——fork 风暴测试
// (100 线程并发 fork)因此超时。锚只读/只写一次且确定性同值(同一
// 设备的窗口阶梯),收敛为只锁锚校验段;并发首启双写同值无害。
func (h *Host) Attach(ctx context.Context, queueFD, contextsFD, syscallFD, courierFD int) (*Attachment, error) {
	// 超时由 supervisor 侧看门狗承担(session 同步调用)。
	space, err := h.sessionSnapshot().SpawnAddressSpace(int64(queueFD), int64(contextsFD), int64(syscallFD), int64(courierFD))
	if err != nil {
		return nil, err
	}
	capacity := uint64(space.Capacity())
	if capacity == 0 {
		_ = space.Detach()
		return nil, errors.New("host: executor 未报告逻辑地址容量")
	}
	h.mu.Lock()
	if h.limit == 0 {
		h.limit = capacity
	}
	limit := h.limit
	h.mu.Unlock()
	if capacity < limit {
		_ = space.Detach()
		return nil, fmt.Errorf("host: 新 executor 的逻辑容量 %d 小于已承诺上限 %d", capacity, limit)
	}
	return &Attachment{proxy: space, GuestLo: 0, GuestHi: limit}, nil
}
