//go:build android && arm64

// Package host 把 gVisor 地址空间请求经 ISentryHost 接到 supervisor。
// 容量延迟学习:首个 attach 的实际容量成为本 sentry 的逻辑上限,
// 后续实例的容量不得低于它(拒绝并拆除)。
package host

import (
	"context"
	"errors"
	"fmt"
	"os"
	"runtime"
	"sync"
	"sync/atomic"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/cache"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/control"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/files"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/memutil"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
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
	cache         *cache.Store
	resources     assets.Resources
	descriptorIDs atomic.Uint64

	mu      sync.Mutex
	session proxy.SentryHostProxy
	limit   uint64
}

func New(containerID, cacheRoot, dbFile string, session proxy.SentryHostProxy, resources assets.Resources) (*Host, error) {
	if resources == nil || containerID == "" || session == nil {
		return nil, fmt.Errorf("host: container or session missing")
	}
	store, err := cache.Open(dbFile, cacheRoot, containerID, resources)
	if err != nil {
		log.Warningf("sentry: native cache unavailable: %v", err)
	}
	return &Host{session: session, cache: store, resources: resources}, nil
}

func (h *Host) NewMemoryFile(name string) (*pgalloc.MemoryFile, error) {
	fd, err := memutil.CreateMemFD(name, linux.MFD_CLOEXEC)
	if err != nil {
		return nil, err
	}
	file := os.NewFile(uintptr(fd), name)
	memory, err := pgalloc.NewMemoryFile(file, pgalloc.MemoryFileOpts{})
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	return memory, nil
}

func (h *Host) SwapHost(session proxy.SentryHostProxy) {
	h.mu.Lock()
	h.session = session
	h.mu.Unlock()
}

func (h *Host) sessionSnapshot() proxy.SentryHostProxy {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.session
}

func (h *Host) Stop(ctx context.Context) error {
	if h.cache != nil {
		return h.cache.Close()
	}
	return nil
}

// LogicalCapacity 在首个实际地址空间建立后确定,后续 fork 沿用。
func (h *Host) LogicalCapacity() uint64 {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.limit
}

type Attachment struct {
	ID         string
	proxy      proxy.AddressSpaceProxy
	control    *control.Client
	files      *files.Table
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

// Attach 引导共享页与 native D-Bus。首个实例的实际容量成为
// 逻辑上限(延迟学习,不再有 PrepareInitial 预拉);后续实例容量
// 须覆盖同一上限。
//
// 宿主回执已使用 supervisor 事务确定的容器容量;物理窗口可以更大。
// 首次并发创建也必须回报相同的逻辑承诺,这里只锁本地容量发布。
func (h *Host) Attach(ctx context.Context, config *hostedpb.ExecutorBootstrap, memory *pgalloc.MemoryFile) (*Attachment, error) {
	config.MemoryDescriptorId = h.descriptorIDs.Add(1)
	encoded, err := proto.Marshal(config)
	if err != nil {
		return nil, err
	}
	// 超时由 supervisor 侧看门狗承担(session 同步调用)。
	sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	clientFD := sockets[0]
	defer func() {
		if clientFD >= 0 {
			_ = unix.Close(clientFD)
		}
	}()
	space, err := h.sessionSnapshot().SpawnAddressSpace(encoded, int64(memory.FD()), int64(sockets[1]))
	_ = unix.Close(sockets[1])
	if err != nil {
		return nil, err
	}
	var ready hostedpb.ExecutorReady
	if err := proto.Unmarshal(space.Ready(), &ready); err != nil {
		_ = space.Detach()
		return nil, fmt.Errorf("host: executor ready: %w", err)
	}
	capacity := ready.Capacity
	if capacity == 0 {
		_ = space.Detach()
		return nil, errors.New("host: executor 未报告逻辑地址容量")
	}
	if ready.Pid <= 0 || ready.SyscallTid <= 0 {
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
	client := &control.Client{Cache: h.cache, Resources: h.resources}
	fd := clientFD
	clientFD = -1 // OpenFD 无论成功失败都接管所有权。
	if err := client.OpenFD(fd); err != nil {
		_ = space.Detach()
		_ = client.Close()
		return nil, err
	}
	table, err := files.New(memory, memory.FD(), config.MemoryDescriptorId, func() uint64 {
		return h.descriptorIDs.Add(1)
	}, 64)
	if err != nil {
		_ = space.Detach()
		_ = client.Close()
		return nil, err
	}
	return &Attachment{ID: space.ID(), proxy: space, control: client, files: table,
		GuestLo: 0, GuestHi: limit, PID: ready.Pid, SyscallTID: ready.SyscallTid}, nil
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

// CloseControl closes the control connection after execution threads stop.
// The original upstream waiter observes disconnection through its watcher.
func (a *Attachment) CloseControl() { _ = a.control.Close() }

func (a *Attachment) PrepareMapping(file memmap.File, fd int, writable bool) error {
	update, err := a.files.Prepare(file, fd, writable)
	if err != nil {
		return err
	}
	return a.publishFiles(update)
}

func (a *Attachment) publishFiles(update *files.Update) error {
	if update == nil {
		return nil
	}
	defer update.Close()
	applied, err := a.control.FilesUpdated(context.Background(), update)
	if err == nil {
		err = a.files.Confirm(update, applied)
	}
	if err != nil {
		_ = a.control.Close()
	}
	return err
}

func (a *Attachment) BeginMapping(fd uint64) error { return a.files.BeginMapping(fd) }

func (a *Attachment) FinishMapping(start, length, fd uint64, anonymous, success bool) {
	a.files.FinishMapping(start, length, fd, anonymous, success)
}

func (a *Attachment) Unmapped(start, length uint64) { a.files.Unmap(start, length) }

func (a *Attachment) NeedsReclaim() bool { return a.files.NeedsReclaim() }

func (a *Attachment) ReclaimFiles(release bool) error {
	update, err := a.files.Reclaim(release)
	if err != nil {
		return err
	}
	return a.publishFiles(update)
}

// CloseFiles is serialized by the owner after its cleanup goroutine exits.
func (a *Attachment) CloseFiles() { a.files.Close() }

func (a *Attachment) Done() <-chan struct{} { return a.control.Done() }
