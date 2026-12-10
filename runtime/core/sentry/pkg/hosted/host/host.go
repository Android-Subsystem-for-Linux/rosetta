//go:build android && arm64

// Package host 把 gVisor 地址空间请求经 IWorkerHost 交给 supervisor 创建 executor。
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
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/control"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/files"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/abi/linux"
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
	descriptorIDs atomic.Uint64

	mu            sync.Mutex
	session       hostSession
	limit         uint64
	openTransport func(proxy.SpawnedExecutor) (executorTransport, error)
}

type hostSession struct {
	process proxy.ProcessHost
	apk     proxy.AssetFiles
}

// ErrUnconfirmedBootstrap marks a failed Spawn call whose executor may already
// hold the syscall message. Other Attach errors either precede delivery or have
// confirmed the original Binder's death before returning.
var ErrUnconfirmedBootstrap = errors.New("executor bootstrap outcome is unknown")

func New(process proxy.ProcessHost, apk proxy.AssetFiles) *Host {
	return &Host{session: hostSession{process: process, apk: apk}}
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
	h.session = hostSession{process: session, apk: session}
	h.mu.Unlock()
}

func (h *Host) ContainerExited(code int64) { h.sessionSnapshot().process.ContainerExited(code) }

func (h *Host) ReadDir(name string) ([]byte, error) { return h.sessionSnapshot().apk.ReadDir(name) }

func (h *Host) OpenAssetFDAsync(name string, cb goasync.Int64Completion) goasync.CancelHandle {
	return h.sessionSnapshot().apk.OpenAssetFDAsync(name, cb)
}

func (h *Host) sessionSnapshot() hostSession {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.session
}

// CommitCapacity 在首个地址空间之前承诺逻辑上限:恢复的 MM 布局来自
// checkpoint,新执行端的容量必须覆盖原上限,否则 Attach 拒绝。
func (h *Host) CommitCapacity(limit uint64) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if limit == 0 || h.limit != 0 {
		return fmt.Errorf("host: 不能承诺逻辑容量 %d,当前上限 %d", limit, h.limit)
	}
	h.limit = limit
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
	worker     proxy.SpawnedExecutor
	transport  executorTransport
	control    *control.Client
	files      *files.Table
	GuestLo    uint64
	GuestHi    uint64
	PID        int32
	SyscallTID int32

	signalsMu     sync.RWMutex
	interrupts    map[uint64]*signalPipe
	kill          *signalPipe
	signalsClosed bool

	closeOnce sync.Once
	closeErr  error
}

type spawnedExecutorCompletion struct {
	resolve func(proxy.SpawnedExecutor)
	reject  func(string, bool)
}

func (c *spawnedExecutorCompletion) Resolve(value proxy.SpawnedExecutor) { c.resolve(value) }
func (c *spawnedExecutorCompletion) Reject(msg string, canceled bool)    { c.reject(msg, canceled) }

func (a *Attachment) Close() error {
	a.closeOnce.Do(func() {
		// Revoking the last kill writer terminates the original kernel process.
		// Transport closure releases the native AIBinder handle; only DetachAsync
		// confirms original IWorker Binder death.
		a.Revoke()
		if a.transport != nil {
			a.transport.Close()
		}
		if a.worker != nil {
			a.closeErr = goasync.AwaitVoid(context.Background(), a.worker.DetachAsync)
		}
	})
	return a.closeErr
}

// abort terminates an executor whose kill pipe may not yet be armed (e.g., when
// openTransport or transport.Attach fails before KillReceiver::bind), requesting
// supervisor stop and waiting for original IWorker Binder death.
func (a *Attachment) abort() error {
	a.closeOnce.Do(func() {
		a.Revoke()
		if a.transport != nil {
			a.transport.Close()
		}
		if a.worker != nil {
			a.closeErr = goasync.AwaitVoid(context.Background(), a.worker.AbortAsync)
		}
	})
	return a.closeErr
}

// Attach 拉起 executor Worker 并经 NDK Binder 直接引导共享页与 native D-Bus。
// 首个实例的实际容量成为逻辑上限;后续实例的物理窗口可以更大,但须覆盖同一上限。
func (h *Host) Attach(ctx context.Context, config *hostedpb.ExecutorBootstrap, memory *pgalloc.MemoryFile) (*Attachment, error) {
	if config.MaximumThreads < 2 {
		return nil, fmt.Errorf("host: 非法的 maximum_threads=%d", config.MaximumThreads)
	}
	config.MemoryDescriptorId = h.descriptorIDs.Add(1)
	encoded, err := proto.Marshal(config)
	if err != nil {
		return nil, err
	}
	sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	clientFD := sockets[0]
	serverFD := sockets[1]
	defer func() {
		if clientFD >= 0 {
			_ = unix.Close(clientFD)
		}
		if serverFD >= 0 {
			_ = unix.Close(serverFD)
		}
	}()
	kill := &signalPipe{}
	if err := kill.init(); err != nil {
		return nil, err
	}
	attachment := &Attachment{kill: kill, interrupts: make(map[uint64]*signalPipe), control: &control.Client{}}
	retained := false
	killArmed := false
	defer func() {
		if !retained {
			if attachment.worker == nil {
				attachment.Revoke()
			} else if !killArmed {
				if err := attachment.abort(); err != nil {
					panic(fmt.Sprintf("executor bootstrap death was not confirmed: %v", err))
				}
			} else if err := attachment.Close(); err != nil {
				// The caller owns shared allocations supplied to this failed attach.
				// Never let it reuse them while the original executor may still run.
				panic(fmt.Sprintf("executor bootstrap death was not confirmed: %v", err))
			}
		}
	}()
	// 先创建并建立重要绑定（尚未交付任何共享内存 FD，失败时可直接回收）。
	worker, err := goasync.Await(ctx, func(resolve func(proxy.SpawnedExecutor), reject func(string, bool)) goasync.CancelHandle {
		return h.sessionSnapshot().process.SpawnExecutorAsync(
			int64(config.MaximumThreads-1),
			&spawnedExecutorCompletion{resolve: resolve, reject: reject},
		)
	})
	if err != nil {
		return nil, err
	}
	attachment.ID, attachment.worker = worker.ID(), worker

	opener := h.openTransport
	if opener == nil {
		opener = openBinderTransport
	}
	transport, err := opener(worker)
	if err != nil {
		return nil, err
	}
	attachment.transport = transport

	readyBytes, err := transport.Attach(encoded, memory.FD(), serverFD, kill.read)
	_ = unix.Close(kill.read)
	kill.read = -1
	_ = unix.Close(serverFD)
	serverFD = -1
	if err != nil {
		return nil, err
	}
	killArmed = true
	var ready hostedpb.ExecutorReady
	if err := proto.Unmarshal(readyBytes, &ready); err != nil {
		return nil, fmt.Errorf("host: executor ready: %w", err)
	}
	capacity := ready.Capacity
	if capacity == 0 {
		return nil, errors.New("host: executor 未报告逻辑地址容量")
	}
	if ready.Pid <= 0 || ready.SyscallTid <= 0 {
		return nil, errors.New("host: executor 没有报告有效的原生身份")
	}
	h.mu.Lock()
	if h.limit == 0 {
		h.limit = capacity
	}
	limit := h.limit
	h.mu.Unlock()
	if capacity < limit {
		return nil, fmt.Errorf("host: 新 executor 的逻辑容量 %d 小于已承诺上限 %d", capacity, limit)
	}
	client := attachment.control
	fd := clientFD
	clientFD = -1 // OpenFD 无论成功失败都接管所有权。
	if err := client.OpenFD(fd); err != nil {
		return nil, err
	}
	usage, err := client.WaitSnapshot(ctx)
	if err != nil {
		return nil, err
	}
	table, err := files.New(memory, memory.FD(), config.MemoryDescriptorId, func() uint64 {
		return h.descriptorIDs.Add(1)
	}, int(usage.SoftLimit))
	if err != nil {
		return nil, err
	}
	attachment.files = table
	table.SetHeadroom(uint64(usage.SoftLimit), uint64(usage.OpenCount), uint64(usage.Reserve))
	attachment.GuestHi = limit
	attachment.PID, attachment.SyscallTID = ready.Pid, ready.SyscallTid
	retained = true
	return attachment, nil
}

// signalPipe owns both ends until Binder has duplicated the receiver end.
// Its writer is borrowed only while Attachment.signalsMu is held.
type signalPipe struct{ read, write int }

func (p *signalPipe) init() error {
	p.read, p.write = -1, -1
	var fds [2]int
	if err := unix.Pipe2(fds[:], unix.O_NONBLOCK|unix.O_CLOEXEC); err != nil {
		return err
	}
	p.read, p.write = fds[0], fds[1]
	if _, err := unix.FcntlInt(uintptr(p.read), unix.F_SETPIPE_SZ, 4096); err != nil {
		p.close()
		return err
	}
	return nil
}
func (p *signalPipe) close() {
	if p.read >= 0 {
		_ = unix.Close(p.read)
		p.read = -1
	}
	if p.write >= 0 {
		_ = unix.Close(p.write)
		p.write = -1
	}
}
func (p *signalPipe) send() error {
	for {
		n, err := unix.Write(p.write, []byte{1})
		switch err {
		case unix.EINTR:
			continue
		case unix.EAGAIN:
			return nil // A full pipe already carries a pending notification.
		case unix.EPIPE:
			return unix.ESRCH
		case nil:
			if n == 1 {
				return nil
			}
			return unix.EIO
		default:
			return err
		}
	}
}

func (a *Attachment) CreateThread(sysmsgID uint64) (int32, error) {
	pipe := &signalPipe{}
	if err := pipe.init(); err != nil {
		return 0, err
	}
	retained := false
	defer func() {
		if !retained {
			pipe.close()
		}
	}()
	if sysmsgID > 1<<32-1 {
		return 0, errors.New("host: sysmsg ID 超出 32 位范围")
	}
	tid, err := a.transport.CreateThread(uint32(sysmsgID), pipe.read)
	_ = unix.Close(pipe.read)
	pipe.read = -1
	if err != nil {
		return 0, err
	}
	if tid <= 0 {
		return 0, errors.New("host: 执行端返回了无效的线程 TID")
	}
	a.signalsMu.Lock()
	defer a.signalsMu.Unlock()
	if a.signalsClosed {
		return 0, unix.ESRCH
	}
	if _, exists := a.interrupts[sysmsgID]; exists {
		return 0, errors.New("host: 重复的 sysmsg 线程")
	}
	a.interrupts[sysmsgID] = pipe
	retained = true
	return tid, nil
}
func (a *Attachment) StartThread(sysmsgID uint64) error {
	if sysmsgID > 1<<32-1 {
		return errors.New("host: sysmsg ID 超出 32 位范围")
	}
	return a.transport.StartThread(uint32(sysmsgID))
}

func (a *Attachment) Interrupt(sysmsgID uint64) error {
	a.signalsMu.RLock()
	defer a.signalsMu.RUnlock()
	if a.signalsClosed {
		return unix.ESRCH
	}
	pipe := a.interrupts[sysmsgID]
	if pipe == nil {
		return unix.EINVAL
	}
	return pipe.send()
}
func (a *Attachment) Kill() error {
	a.signalsMu.RLock()
	defer a.signalsMu.RUnlock()
	if a.signalsClosed {
		return unix.ESRCH
	}
	return a.kill.send()
}

// Revoke terminates the executor and cancels transport waits. Closing the
// kill writer triggers SIGKILL via POLL_HUP; it does not confirm process death.
func (a *Attachment) Revoke() {
	a.signalsMu.Lock()
	if !a.signalsClosed {
		a.signalsClosed = true
		a.kill.close()
		for _, pipe := range a.interrupts {
			pipe.close()
		}
	}
	a.signalsMu.Unlock()
	_ = a.control.Close()
}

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

func (a *Attachment) ReclaimDelay() (time.Duration, bool) { return a.files.ReclaimDelay() }

func (a *Attachment) SetProcessName(name string) error {
	return a.control.SetProcessName(context.Background(), name)
}

func (a *Attachment) SnapshotChanged() <-chan struct{} { return a.control.SnapshotChanged() }

func (a *Attachment) ApplyPendingPressure() {
	if pressure := a.control.TakeSnapshot(); pressure != nil {
		a.files.SetHeadroom(uint64(pressure.SoftLimit), uint64(pressure.OpenCount), uint64(pressure.Reserve))
	}
}

func (a *Attachment) ReclaimFiles(flush bool) error {
	update, err := a.files.Reclaim(flush)
	if err != nil {
		return err
	}
	return a.publishFiles(update)
}

// CloseFiles is serialized by the owner after its cleanup goroutine exits.
func (a *Attachment) CloseFiles() { a.files.Close() }

func (a *Attachment) Done() <-chan struct{} { return a.control.Done() }
