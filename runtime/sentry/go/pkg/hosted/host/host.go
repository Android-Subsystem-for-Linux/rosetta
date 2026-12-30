//go:build android && arm64

// Package host 把 gVisor 地址空间请求经 EmployeeHost 交给 Supervisor 创建 executor。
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

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/files"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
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
	openTransport func(proxy.SpawnedExecutor) (ExecutorTransport, error)
}

type hostSession struct {
	process proxy.ProcessHost
	apk     proxy.AssetFiles
	usb     proxy.USBHost
}

func New(process proxy.ProcessHost, apk proxy.AssetFiles, usb proxy.USBHost) *Host {
	return &Host{session: hostSession{process: process, apk: apk, usb: usb}}
}

// NewWithTransport lets standalone CLI test harnesses substitute the NDK Binder
// transport when running outside an Android Zygote process.
func NewWithTransport(
	process proxy.ProcessHost,
	apk proxy.AssetFiles,
	open func(proxy.SpawnedExecutor) (ExecutorTransport, error),
) *Host {
	return &Host{
		session:       hostSession{process: process, apk: apk},
		openTransport: open,
	}
}

func (*Host) NewMemoryFile(name string) (*pgalloc.MemoryFile, error) {
	fd, err := memutil.CreateMemFD(name, linux.MFD_CLOEXEC)
	if err != nil {
		return nil, err
	}
	file := os.NewFile(uintptr(fd), name)
	memory, err := pgalloc.NewMemoryFile(file, pgalloc.MemoryFileOpts{
		DelayedEviction: pgalloc.DelayedEvictionManual,
	})
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	return memory, nil
}

func (h *Host) SwapHost(session proxy.SentryHostProxy) {
	h.mu.Lock()
	h.session = hostSession{process: session, apk: session, usb: session}
	h.mu.Unlock()
}

func (h *Host) ContainerExited(code int64) { h.sessionSnapshot().process.ContainerExited(code) }

// EnsureSingleton asks Supervisor to start or heal a shared singleton Employee by type.
func (h *Host) EnsureSingleton(ctx context.Context, employeeType string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	return h.sessionSnapshot().process.EnsureSingleton(ctx, employeeType)
}

func (h *Host) OpenAssetSlice(ctx context.Context, name string) (proxy.AssetSlice, error) {
	if err := ctx.Err(); err != nil {
		return proxy.AssetSlice{FD: -1}, err
	}
	return h.sessionSnapshot().apk.OpenAssetSlice(ctx, name)
}

func (h *Host) OpenUSBDevice(ctx context.Context, deviceID int64, requestPermission bool) (proxy.USBOpenResult, error) {
	if err := ctx.Err(); err != nil {
		return proxy.USBOpenResult{FD: -1}, err
	}
	usb := h.sessionSnapshot().usb
	if usb == nil {
		return proxy.USBOpenResult{FD: -1, Errno: int64(unix.ENODEV)}, nil
	}
	return usb.OpenUSBDevice(ctx, deviceID, requestPermission)
}

func (h *Host) ReleaseUSBLease() {
	if usb := h.sessionSnapshot().usb; usb != nil {
		usb.ReleaseUSBLease()
	}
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
	if limit == 0 || limit%hosted.ProtocolAlign != 0 || h.limit != 0 {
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
	ID           string
	employee     proxy.SpawnedExecutor
	transport    ExecutorTransport
	pressure     *pressureScanner
	pressureWake chan struct{}
	files        *files.Table
	GuestHi      uint64
	PID          int32
	SyscallTID   int32

	signalsMu     sync.RWMutex
	interrupts    map[uint64]*signalPipe
	kill          *signalPipe
	signalsClosed bool

	closeOnce sync.Once
	closeErr  error
}

func (a *Attachment) Close() error {
	return a.closeWith(false)
}

// abort terminates an executor whose kill pipe may not yet be armed (e.g., when
// openTransport or transport.Attach fails before KillReceiver::bind), requesting
// supervisor stop and waiting for original EmployeeControl Binder death.
func (a *Attachment) abort() error {
	return a.closeWith(true)
}

func (a *Attachment) closeWith(abort bool) error {
	a.closeOnce.Do(func() {
		// Revoking the last kill writer terminates the original kernel process.
		// Transport closure releases the native AIBinder handle; only Detach
		// (or Abort before killArmed) confirms original EmployeeControl Binder death.
		a.Revoke()
		if a.pressure != nil {
			a.pressure.Close()
		}
		if a.transport != nil {
			a.transport.Close()
		}
		if a.employee != nil {
			if abort {
				a.closeErr = a.employee.Abort(context.Background())
			} else {
				a.closeErr = a.employee.Detach(context.Background())
			}
		}
	})
	return a.closeErr
}

// Attach 拉起 executor Employee 并经 NDK Binder 直接引导共享页、映射控制与 FD 压力回调。
// 首个实例的实际容量成为逻辑上限;后续实例的物理窗口可以更大,但须覆盖同一上限。
func (h *Host) Attach(ctx context.Context, config *hostedpb.ExecutorBootstrap, memory *pgalloc.MemoryFile) (*Attachment, error) {
	if config.MaximumThreads < 1 || config.MaximumThreads > 128 {
		return nil, fmt.Errorf("host: 非法的 maximum_threads=%d", config.MaximumThreads)
	}
	config.MemoryDescriptorId = h.descriptorIDs.Add(1)
	encoded, err := proto.Marshal(config)
	if err != nil {
		return nil, err
	}
	kill := &signalPipe{}
	if err := kill.init(); err != nil {
		return nil, err
	}
	attachment := &Attachment{
		kill:         kill,
		interrupts:   make(map[uint64]*signalPipe),
		pressureWake: make(chan struct{}, 1),
	}
	retained := false
	killArmed := false
	defer func() {
		if !retained {
			if attachment.employee == nil {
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
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	// 先创建并建立重要绑定（尚未交付任何共享内存 FD，失败时可直接回收）。
	employee, err := h.sessionSnapshot().process.SpawnExecutor(ctx, int64(config.MaximumThreads))
	if err != nil {
		return nil, err
	}
	attachment.ID, attachment.employee = employee.ID(), employee

	opener := h.openTransport
	if opener == nil {
		opener = openBinderTransport
	}
	transport, err := opener(employee)
	if err != nil {
		return nil, err
	}
	attachment.transport = transport

	readyBytes, procFdDir, procLimitsFD, err := transport.Attach(encoded, memory.FD(), kill.read)
	_ = unix.Close(kill.read)
	kill.read = -1
	if err != nil {
		if procFdDir >= 0 {
			_ = unix.Close(procFdDir)
		}
		if procLimitsFD >= 0 {
			_ = unix.Close(procLimitsFD)
		}
		return nil, err
	}
	killArmed = true
	attachment.pressure = newPressureScanner(procFdDir, procLimitsFD)
	if procFdDir < 0 || procLimitsFD < 0 {
		return nil, errors.New("host: executor attach 未提供有效的 procfs FD")
	}
	var ready hostedpb.ExecutorReady
	if err := proto.Unmarshal(readyBytes, &ready); err != nil {
		return nil, fmt.Errorf("host: executor ready: %w", err)
	}
	capacity := ready.Capacity
	if capacity == 0 || capacity%hosted.ProtocolAlign != 0 {
		return nil, fmt.Errorf("host: executor 报告的逻辑地址容量 %#x 非法（须按 %#x 对齐）", capacity, hosted.ProtocolAlign)
	}
	if ready.Pid <= 0 || ready.SyscallTid <= 0 {
		return nil, errors.New("host: executor 没有报告有效的原生身份")
	}
	initial, err := attachment.pressure.InitialSample()
	if err != nil {
		return nil, fmt.Errorf("host: executor 初始 FD 采样失败: %w", err)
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
	table, err := files.New(memory, memory.FD(), config.MemoryDescriptorId, func() uint64 {
		return h.descriptorIDs.Add(1)
	}, int(initial.SoftLimit))
	if err != nil {
		return nil, err
	}
	attachment.files = table
	table.SetHeadroom(uint64(initial.SoftLimit), uint64(initial.OpenCount), uint64(pressureReserve))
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
	if _, err := unix.FcntlInt(uintptr(p.read), unix.F_SETPIPE_SZ, os.Getpagesize()); err != nil {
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

func (a *Attachment) CreateThread(threadID uint64) (int32, error) {
	if threadID > 1<<32-1 {
		return 0, errors.New("host: 线程 ID 超出 32 位范围")
	}
	pipe := &signalPipe{}
	if err := pipe.init(); err != nil {
		return 0, err
	}
	readFD := pipe.read
	pipe.read = -1
	defer func() { _ = unix.Close(readFD) }()

	// Pre-register the write-only pipe before RPC so an interrupt arriving right
	// after the new thread starts executing never races with registration.
	a.signalsMu.Lock()
	if a.signalsClosed {
		a.signalsMu.Unlock()
		pipe.close()
		return 0, unix.ESRCH
	}
	if _, exists := a.interrupts[threadID]; exists {
		a.signalsMu.Unlock()
		pipe.close()
		return 0, fmt.Errorf("host: 重复的执行线程 %d", threadID)
	}
	a.interrupts[threadID] = pipe
	a.signalsMu.Unlock()

	tid, err := a.transport.CreateThread(uint32(threadID), readFD)
	if err == nil && tid <= 0 {
		err = errors.New("host: 执行端返回了无效的线程 TID")
	}
	if err != nil {
		a.signalsMu.Lock()
		if !a.signalsClosed && a.interrupts[threadID] == pipe {
			delete(a.interrupts, threadID)
			pipe.close()
		}
		a.signalsMu.Unlock()
		return 0, err
	}
	return tid, nil
}

func (a *Attachment) Interrupt(threadID uint64) error {
	a.signalsMu.RLock()
	defer a.signalsMu.RUnlock()
	if a.signalsClosed {
		return unix.ESRCH
	}
	pipe := a.interrupts[threadID]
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
	if a.transport != nil {
		a.transport.Cancel()
	}
}

func (a *Attachment) PrepareMapping(file memmap.File, fd int, writable bool) error {
	update, err := a.files.Prepare(file, fd, writable)
	if err != nil {
		return err
	}
	return a.publishFiles(update)
}

func encodeFilesUpdate(update *files.Update) ([]byte, []int, error) {
	msg := &hostedpb.FilesUpdate{
		BaseRevision: update.BaseRevision,
		Revision:     update.Revision,
		Descriptors:  make([]*hostedpb.DescriptorImport, len(update.Descriptors)),
		Upsert:       make([]*hostedpb.SourceBinding, len(update.Upsert)),
		Removed:      update.Removed,
		Retired:      update.Retired,
	}
	for i, d := range update.Descriptors {
		msg.Descriptors[i] = &hostedpb.DescriptorImport{
			Id:      d.ID,
			FdIndex: d.FDIndex,
			Kind:    hostedpb.DescriptorKind(d.Kind),
		}
	}
	for i, b := range update.Upsert {
		msg.Upsert[i] = &hostedpb.SourceBinding{
			SourceFd:     b.SourceFD,
			DescriptorId: b.DescriptorID,
		}
	}
	encoded, err := proto.Marshal(msg)
	if err != nil {
		return nil, nil, err
	}
	fds := make([]int, len(update.Files))
	for i, file := range update.Files {
		fds[i] = int(file.Fd())
	}
	return encoded, fds, nil
}

func (a *Attachment) publishFiles(update *files.Update) error {
	if update == nil {
		return nil
	}
	defer update.Close()
	encoded, fds, err := encodeFilesUpdate(update)
	if err != nil {
		a.Revoke()
		return err
	}
	applied, err := a.transport.FilesUpdated(encoded, fds)
	if err == nil && applied != update.Revision {
		err = fmt.Errorf("mapping resources: acknowledged %d, expected %d", applied, update.Revision)
	}
	if err == nil {
		err = a.files.Confirm(update, applied)
	}
	if err == nil && (len(update.Descriptors) != 0 || len(update.Retired) != 0) {
		select {
		case a.pressureWake <- struct{}{}:
		default:
		}
	}
	if err != nil {
		a.Revoke()
	}
	return err
}

func (a *Attachment) BeginMapping(fd uint64) error { return a.files.BeginMapping(fd) }

func (a *Attachment) FinishMapping(start, length, fd uint64, success bool) {
	a.files.FinishMapping(start, length, fd, success)
}

func (a *Attachment) Unmapped(start, length uint64) { a.files.Unmap(start, length) }

func (a *Attachment) NeedsReclaim() bool { return a.files.NeedsReclaim() }

func (a *Attachment) ReclaimDelay() (time.Duration, bool) { return a.files.ReclaimDelay() }

func (a *Attachment) SetProcessName(name string) error {
	return a.transport.SetProcessName([]byte(name))
}

func (a *Attachment) SetProcessPriority(nice int) error {
	return a.transport.SetProcessPriority(nice)
}

func (a *Attachment) PressureWake() <-chan struct{} { return a.pressureWake }

func (a *Attachment) PressureInitialDelay() time.Duration {
	if a.pressure == nil {
		return pressureMaxIdle
	}
	return a.pressure.InitialDelay()
}

func (a *Attachment) PressureEventDelay(now time.Time) time.Duration {
	if a.pressure == nil {
		return pressureMerge
	}
	return a.pressure.EventDelay(now)
}

func (a *Attachment) SamplePressure(event bool) (Snapshot, bool, time.Duration, error) {
	if a.pressure == nil {
		return Snapshot{}, false, pressureMaxIdle, nil
	}
	return a.pressure.Sample(event)
}

func (a *Attachment) ApplyPressure(snap Snapshot) {
	a.files.SetHeadroom(uint64(snap.SoftLimit), uint64(snap.OpenCount), uint64(pressureReserve))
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

func (a *Attachment) Done() <-chan struct{} {
	if a.transport != nil {
		return a.transport.Done()
	}
	closed := make(chan struct{})
	close(closed)
	return closed
}
