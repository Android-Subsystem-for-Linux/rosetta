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

	"github.com/LukeXeon/rosetta/core/pkg/workers/control"
	"github.com/LukeXeon/rosetta/core/pkg/workers/proxy"
	"golang.org/x/sys/unix"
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

// LogicalCapacity 在首个实际地址空间建立后确定,后续 fork 沿用。
func (h *Host) LogicalCapacity() uint64 {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.limit
}

type Attachment struct {
	proxy      proxy.AddressSpaceProxy
	control    *control.Client
	GuestLo    uint64
	GuestHi    uint64
	PID        int32
	SyscallTID int32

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
// 宿主回执已使用 supervisor 事务确定的容器容量;物理窗口可以更大。
// 首次并发创建也必须回报相同的逻辑承诺,这里只锁本地容量发布。
func (h *Host) Attach(ctx context.Context, config *proxy.ExecutorConfig, memoryFileFD, courierFD int) (*Attachment, error) {
	// 超时由 supervisor 侧看门狗承担(session 同步调用)。
	sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	clientFD := sockets[0]
	defer func() {
		if clientFD >= 0 {
			unix.Close(clientFD)
		}
	}()
	space, err := h.sessionSnapshot().SpawnAddressSpace(config, int64(memoryFileFD), int64(courierFD), int64(sockets[1]))
	unix.Close(sockets[1])
	if err != nil {
		return nil, err
	}
	capacity := uint64(space.Capacity())
	if capacity == 0 {
		_ = space.Detach()
		return nil, errors.New("host: executor 未报告逻辑地址容量")
	}
	if space.PID() <= 0 || space.SyscallTID() <= 0 {
		_ = space.Detach()
		return nil, errors.New("host: executor 没有报告有效的原生身份")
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
	client := new(control.Client)
	fd := clientFD
	clientFD = -1 // OpenFD 无论成功失败都接管所有权。
	if err := client.OpenFD(fd); err != nil {
		_ = space.Detach()
		_ = client.Close()
		return nil, err
	}
	return &Attachment{proxy: space, control: client, GuestLo: 0, GuestHi: limit, PID: int32(space.PID()), SyscallTID: int32(space.SyscallTID())}, nil
}

func (a *Attachment) CreateThread(sysmsgID uint64) (int32, error) {
	tid, err := a.proxy.CreateThread(int64(sysmsgID))
	if err == nil && (tid <= 0 || tid > 1<<31-1) {
		return 0, errors.New("host: 执行端返回了无效的线程 TID")
	}
	return int32(tid), err
}
func (a *Attachment) StartThread(sysmsgID uint64) error { return a.proxy.StartThread(int64(sysmsgID)) }

// Tgkill 只代办原宿主调用,目标仍由上游 sysmsgThreads 选择。
func (a *Attachment) Tgkill(tgid, tid, signo int32) error {
	return a.control.Tgkill(context.Background(), tgid, tid, signo)
}

// 只有 courier HUP 已确认原进程死亡后才关闭持有的控制端点。
func (a *Attachment) CloseControl() { _ = a.control.Close() }
