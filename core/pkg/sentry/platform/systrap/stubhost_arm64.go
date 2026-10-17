//go:build arm64

package systrap

import (
	"context"
	"errors"
	"fmt"
	"runtime"
	"sync"
	"sync/atomic"
	"time"
	"unsafe"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	hostedfiles "github.com/LukeXeon/rosetta/core/pkg/hosted/files"
	hostedhost "github.com/LukeXeon/rosetta/core/pkg/hosted/host"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/usertrap"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/hostsyscall"
	"gvisor.dev/gvisor/pkg/pool"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/hostmm"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/usage"
)

// stubHost 只承载 executor Worker 与上游 stub 进程之间的结构差异:
//   - 出生:地址空间由 Supervisor 分配的 executor 承载,不 clone stub 进程;
//   - 线程:sysmsg 线程经 attachment 创建,不经 ptrace;
//   - stub syscall:沿用原 syscall 消息与 futex,由执行端的 syscall 线程完成;
//   - 映射:文件 FD 先经 FilesUpdated 交付,再提交原 mmap;
//   - 中断:每线程 pipe 的内核异步通知绑定原始线程身份;
//   - 存活与回收:断线取消执行等待;最终退役须确认原 Worker Binder 死亡。
//
// 共享消息、队列、Context、调度与中断目标选择均走上游实现。
type stubHost struct {
	host        *hostedhost.Host
	pool        subprocessPool
	closing     bool // protected by pool.mu
	destroyOnce sync.Once
	sessions    map[string]*stubSession // protected by pool.mu
	// A lost bootstrap reply can leave an unconfirmed holder of the message.
	// Preserve this private MemoryFile until Sentry process exit in that case.
	retainMemoryFile atomic.Bool
}

// fetch follows the upstream available-list/refcount semantics. The list is
// private to this hosted platform, so an executor never changes container identity.
func (h *stubHost) fetch() (*subprocess, error) {
	for {
		h.pool.mu.Lock()
		if h.closing {
			h.pool.mu.Unlock()
			return nil, errDeadSubprocess
		}
		if len(h.pool.available) == 0 {
			h.pool.mu.Unlock()
			return nil, nil
		}
		index := len(h.pool.available) - 1
		s := h.pool.available[index]
		h.pool.available = h.pool.available[:index]
		if s.alive() {
			s.host.phase.Store(uint32(executorActive))
			s.subprocessRefs.InitRefs()
			s.usertrap = usertrap.New()
			h.pool.mu.Unlock()
			return s, nil
		}
		h.pool.mu.Unlock()
		s.disposeHosted()
	}
}

func (h *stubHost) put(s *subprocess) bool {
	const maximumIdle = 4
	h.pool.mu.Lock()
	defer h.pool.mu.Unlock()
	if h.closing || !s.alive() || !s.host.initialized.Load() || len(h.pool.available) >= maximumIdle {
		return false
	}
	s.host.phase.Store(uint32(executorIdle))
	h.pool.available = append(h.pool.available, s)
	return true
}

func (h *stubHost) isClosing() bool {
	h.pool.mu.Lock()
	defer h.pool.mu.Unlock()
	return h.closing
}

// BeginHostedShutdown runs before Kernel.Close: no subsequent context release
// may cache an instance, and all already-idle instances are retired now.
func (p *Systrap) BeginHostedShutdown() {
	if p.stubHost == nil {
		return
	}
	h := p.stubHost
	h.pool.mu.Lock()
	h.closing = true
	idle := h.pool.available
	h.pool.available = nil
	h.pool.mu.Unlock()
	for _, s := range idle {
		s.disposeHosted()
	}
}

// FinishHostedShutdown runs after tasks/MM/context references have drained.
func (p *Systrap) FinishHostedShutdown() {
	if p.stubHost != nil && !p.stubHost.retainMemoryFile.Load() {
		p.stubHost.destroyOnce.Do(func() { p.memoryFile.Destroy() })
	}
}

func (h *stubHost) capacity() uint64 { return h.host.LogicalCapacity() }

type sharedRegion struct {
	file   memmap.FileRange
	sentry uintptr
}

// executorPhase is private management state; it is never part of the systrap ABI.
type executorPhase uint32

const (
	executorActive executorPhase = iota
	executorCleaning
	executorIdle
	executorRetiring
)

func (p executorPhase) proto() hostedpb.ExecutorPhase {
	switch p {
	case executorActive:
		return hostedpb.ExecutorPhase_ACTIVE
	case executorCleaning:
		return hostedpb.ExecutorPhase_CLEANING
	case executorIdle:
		return hostedpb.ExecutorPhase_IDLE
	case executorRetiring:
		return hostedpb.ExecutorPhase_RETIRING
	default:
		return hostedpb.ExecutorPhase_UNSPECIFIED
	}
}

type stubSession struct {
	phase       atomic.Uint32
	owner       *stubHost
	disposeOnce sync.Once
	subprocess  *subprocess
	attachment  *hostedhost.Attachment
	// A failed bootstrap can lose its reply after handing the message to an
	// executor. Without its Binder, retain that allocation until Sentry exits.
	bootstrapUnconfirmed bool
	done                 chan struct{}
	initialized          atomic.Bool
	deadOnce             sync.Once
	shared               []sharedRegion
	reclaimWake          chan struct{}
	reclaimDone          chan struct{}
}

// NewHosted 不预拉进程、不创建 source；地址空间按需创建并在本容器复用。首个真正的地址
// 空间先向执行端学习容量,MM 随后才读取 MaxUserAddress 建立布局。
func NewHosted(opts platform.Options, host *hostedhost.Host, nativeThreads int, maximum hostarch.Addr) (*Systrap, error) {
	if host == nil || nativeThreads < 1 || nativeThreads > 128 || maximum != 0 {
		return nil, fmt.Errorf("systrap: 宿主或线程参数非法;容量必须由真实执行端承诺")
	}
	configureSystrapAddressSpace()
	archState.Init()
	maxSysmsgThreads = nativeThreads
	maxChildThreads = nativeThreads + 1
	neverEnableFastPath = opts.DisableFastPath || min(runtime.NumCPU(), runtime.GOMAXPROCS(0)) == 1
	initSleepTimeouts()
	// The DBT round trip includes translation entry checks and state handoff.
	// Give the existing adaptive paths time to cover it before parking. The
	// native stub constructor retains its original timeout.
	const dbtSpinTimeoutNS uint64 = 200000
	deepSleepTimeout = max(1, cputicksFreq()*dbtSpinTimeoutNS/1000000000)
	initSysmsgThreadPriority()
	initHostedLayout()
	memory, err := host.NewMemoryFile("systrap-memory")
	if err != nil {
		return nil, err
	}
	if !neverEnableFastPath {
		latencyMonitoring.Do(func() { go controlFastPath() })
	}
	memBarrier := <-hostmm.Probe(false)
	return &Systrap{UseHostGlobalMemoryBarrier: platform.UseHostGlobalMemoryBarrier{MemBarrier: memBarrier},
		memoryFile: memory, stubHost: &stubHost{host: host, sessions: make(map[string]*stubSession)}}, nil
}

func initHostedLayout() {
	// 这是私有协议区的逻辑标签,不在 sentry 或执行端原地 mmap。
	// 执行端使用独立私有投影,guest 逻辑窗口与它互不重叠。
	stubStart = 1 << 47
	stubSysmsgStart = stubStart
	stubSysmsgStack = stubStart + sysmsg.PerThreadMemSize
	stubContextQueueRegion = stubSysmsgStack + sysmsg.PerThreadMemSize*uintptr(maxChildThreads)
	stubContextQueueRegionLen, _ = hostarch.PageRoundUp(unsafe.Sizeof(contextQueue{}))
	stubSpinningThreadQueueAddr = stubContextQueueRegion + stubContextQueueRegionLen
	stubContextRegion = stubSpinningThreadQueueAddr + sysmsg.SpinningQueueMemSize
	stubContextRegionLen = sysmsg.AllocatedSizeofThreadContextStruct * (maxGuestContexts + 1)
	stubEnd = stubContextRegion + stubContextRegionLen
}

func (p *Systrap) newHostedSubprocess() (result *subprocess, resultErr error) {
	if available, err := p.stubHost.fetch(); err != nil || available != nil {
		return available, err
	}
	s := &subprocess{
		faultedContexts:   make(map[*platformContext]struct{}),
		sysmsgStackPool:   pool.Pool{Start: 0, Limit: uint64(maxChildThreads)},
		threadContextPool: pool.Pool{Start: 0, Limit: maxGuestContexts}, memoryFile: p.memoryFile,
		sysmsgThreads: make(map[uint32]*sysmsgThread), usertrap: usertrap.New(),
	}
	s.InitRefs()
	defer func() {
		if resultErr != nil {
			if s.host != nil {
				s.host.initialized.Store(false)
			}
			s.DecRef(s.release)
			var contextErr *platform.ContextError
			if !errors.As(resultErr, &contextErr) {
				resultErr = &platform.ContextError{Err: resultErr, Errno: unix.EAGAIN}
			}
		}
	}()
	h := &stubSession{owner: p.stubHost, subprocess: s, done: make(chan struct{}),
		reclaimWake: make(chan struct{}, 1), reclaimDone: make(chan struct{})}
	s.host = h
	// syscall 消息仍从上游 memoryFile 分配,布局和 futex 序号不变。
	id, ok := s.sysmsgStackPool.Get()
	if !ok {
		panic("缺少 syscall 共享栈句柄")
	}
	fr, err := s.memoryFile.Allocate(syscallThreadMessageSize, pgalloc.AllocOpts{Kind: usage.System, Dir: pgalloc.TopDown})
	if err != nil {
		return nil, err
	}
	t := &syscallThread{subproc: s, stackRange: fr, stubAddr: stubSysmsgStack + sysmsg.PerThreadMemSize*uintptr(id), thread: &thread{sysmsgStackID: id, host: h}}
	s.syscallThread = t
	sentry, errno := hostsyscall.RawSyscall6(unix.SYS_MMAP, 0, syscallThreadMessageSize,
		unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED, uintptr(s.memoryFile.FD()), uintptr(fr.Start))
	if errno != 0 {
		return nil, fmt.Errorf("syscall 消息映射: %w", errno)
	}
	t.sentryAddr = sentry
	t.initRequestReplyAddresses(sentry)
	features := cpuid.HostFeatureSet()
	config := &hostedpb.ExecutorBootstrap{
		MinimumCapacity: p.stubHost.capacity(), StubStart: uint64(stubStart), StubEnd: uint64(stubEnd),
		ContextQueue: uint64(stubContextQueueRegion), ContextRegion: uint64(stubContextRegion), SpinningQueue: uint64(stubSpinningThreadQueueAddr),
		SysmsgStack: uint64(stubSysmsgStack), PerThreadMemory: sysmsg.PerThreadMemSize, SharedStackOffset: sysmsg.PerThreadSharedStackOffset,
		MessageOffset: sysmsg.MsgOffsetFromSharedStack, SyscallFileOffset: fr.Start, SyscallStubAddress: uint64(t.stubAddr),
		MemoryFileId: int32(s.memoryFile.FD()), DeepSleepTicks: uint64(deepSleepTimeout), MaximumThreads: uint32(maxChildThreads),
		Hwcap1: uint64(features.AllowedHWCap1()), Hwcap2: uint64(features.AllowedHWCap2()),
		ThreadPriority: int32(sysmsgThreadPriority),
	}
	attachment, err := p.stubHost.host.Attach(context.Background(), config, s.memoryFile)
	if err != nil {
		h.bootstrapUnconfirmed = errors.Is(err, hostedhost.ErrUnconfirmedBootstrap)
		return nil, &platform.ContextError{Err: err, Errno: unix.EAGAIN}
	}
	h.attachment = attachment
	h.owner.pool.mu.Lock()
	h.owner.sessions[attachment.ID] = h
	h.owner.pool.mu.Unlock()
	t.thread.tgid = attachment.PID
	t.thread.tid = attachment.SyscallTID
	go h.watch()
	go h.reclaimFiles()
	s.unmap()
	s.mapSharedRegions()
	s.mapPrivateRegions()
	h.initialized.Store(true)
	if !h.alive() {
		return nil, &platform.ContextError{Err: errDeadSubprocess, Errno: unix.EAGAIN}
	}
	atomic.AddUint32(&s.contextQueue.numThreadsToWakeup, 1)
	if err := s.createSysmsgThread(); err != nil {
		return nil, &platform.ContextError{Err: err, Errno: unix.EAGAIN}
	}
	s.numSysmsgThreads++
	if p.stubHost.isClosing() {
		return nil, errDeadSubprocess
	}
	return s, nil
}

func (h *stubSession) markDead() {
	h.deadOnce.Do(func() {
		s := h.subprocess
		s.dead.Store(true)
		if s.syscallThread != nil && s.syscallThread.sentryMessage != nil {
			// 同时改变 futex 值,封住"检查 dead 后、入睡前"的丢唤醒窗口。
			atomic.AddUint32(&s.syscallThread.sentryMessage.state, 1)
			_ = futexWakeUint32(&s.syscallThread.sentryMessage.state)
		}
		if h.initialized.Load() {
			s.wakeAllContexts()
		}
	})
}

func (h *stubSession) watch() {
	<-h.attachment.Done()
	h.markDead()
	close(h.done)
}

// Reclaim only from confirmed mapping results. This goroutine coalesces idle
// evictions and shares the original serialization boundary with mmap.
func (h *stubSession) reclaimFiles() {
	defer close(h.reclaimDone)
	age := time.NewTicker(hostedfiles.ReclaimInterval)
	defer age.Stop()
	usage := time.NewTicker(time.Second)
	defer usage.Stop()
	for {
		var snapshot *hostedpb.ExecutorResourceUsage
		select {
		case <-h.done:
			return
		case <-h.reclaimWake:
		case <-age.C:
		case <-usage.C:
			var err error
			snapshot, err = h.attachment.ResourceUsage()
			if err != nil {
				h.attachment.Revoke()
				return
			}
		}
		h.subprocess.syscallThreadMu.Lock()
		if h.alive() {
			if snapshot != nil {
				h.attachment.ApplyResourceUsage(snapshot)
			}
			if err := h.attachment.ReclaimFiles(false); err != nil {
				h.attachment.Revoke()
			}
		}
		h.subprocess.syscallThreadMu.Unlock()
	}
}

func (h *stubSession) wakeReclaim() {
	if h.attachment.NeedsReclaim() {
		select {
		case h.reclaimWake <- struct{}{}:
		default:
		}
	}
}

func (h *stubSession) mapFile(file memmap.File, fd int, writable bool, args ...arch.SyscallArgument) error {
	s := h.subprocess
	return s.withAliveRLock(func() error {
		s.syscallThreadMu.Lock()
		defer s.syscallThreadMu.Unlock()
		if err := h.attachment.PrepareMapping(file, fd, writable); err != nil {
			return err
		}
		_, err := h.syscall(s.syscallThread, unix.SYS_MMAP, args...)
		return err
	})
}

func (h *stubSession) alive() bool {
	if h.subprocess.dead.Load() {
		return false
	}
	if h.attachment == nil {
		return false
	}
	select {
	case <-h.attachment.Done():
		h.markDead()
		return false
	default:
		return true
	}
}

func (h *stubSession) createThread() (*thread, error) {
	id, ok := h.subprocess.sysmsgStackPool.Get()
	if !ok {
		return nil, fmt.Errorf("sysmsg 线程句柄耗尽")
	}
	tid, err := h.attachment.CreateThread(id)
	if err != nil {
		h.subprocess.sysmsgStackPool.Put(id)
		return nil, err
	}
	return &thread{tgid: h.attachment.PID, tid: tid, sysmsgStackID: id, host: h}, nil
}

// The original message carries the unchanged source FD number. The caller
// holds syscallThreadMu, so an association cannot change during this mmap.
func (h *stubSession) syscall(t *syscallThread, number uintptr, args ...arch.SyscallArgument) (uintptr, error) {
	if !h.alive() {
		return 0, errDeadSubprocess
	}
	mapped := false
	if number == unix.SYS_MMAP && len(args) >= 6 {
		anonymous := args[3].Value&unix.MAP_ANONYMOUS != 0
		if !anonymous {
			if err := h.attachment.BeginMapping(uint64(args[4].Value)); err != nil {
				return 0, err
			}
		}
		defer func() {
			h.attachment.FinishMapping(uint64(args[0].Value), uint64(args[1].Value),
				uint64(args[4].Value), anonymous, mapped)
			h.wakeReclaim()
		}()
	}
	value, err := t.syscall(number, args...)
	if err != nil {
		return 0, err
	}
	mapped = true
	if number == unix.SYS_MUNMAP && len(args) >= 2 {
		h.attachment.Unmapped(uint64(args[0].Value), uint64(args[1].Value))
		h.wakeReclaim()
	}
	return value, nil
}

// The wire operation is upstream syscallThread.syscall. Only waiting differs:
// an AMS-owned executor may die without killing its Sentry, so cancellation
// must also observe markDead's state change before entering FUTEX_WAIT.
func (h *stubSession) waitSyscall(message *syscallSentryMessage, sequence uint32) error {
	for {
		if h.subprocess.dead.Load() {
			return errDeadSubprocess
		}
		_, _, errno := unix.Syscall6(unix.SYS_FUTEX, uintptr(unsafe.Pointer(&message.state)), linux.FUTEX_WAIT, uintptr(sequence), 0, 0, 0)
		if h.subprocess.dead.Load() {
			return errDeadSubprocess
		}
		if errno == 0 {
			return nil
		}
		if errno != unix.EINTR && errno != unix.EAGAIN {
			return fmt.Errorf("syscall 消息等待: %w", errno)
		}
	}
}

func (s *subprocess) trackSharedRegion(fr memmap.FileRange, sentry uintptr) {
	if s.host != nil {
		s.host.shared = append(s.host.shared, sharedRegion{file: fr, sentry: sentry})
	}
}

func (s *subprocess) releaseHosted() {
	// Release already performed the original unmap; DecRef invokes this only
	// after every context reference is gone. Never attach/reset a live executor.
	if s.host.attachment == nil {
		s.disposeHosted()
		return
	}
	s.syscallThreadMu.Lock()
	err := s.host.attachment.ReclaimFiles(true)
	s.syscallThreadMu.Unlock()
	if err == nil && s.host.owner.put(s) {
		return
	}
	s.disposeHosted()
}

func (s *subprocess) disposeHosted() {
	h := s.host
	h.disposeOnce.Do(func() {
		h.phase.Store(uint32(executorRetiring))
		defer func() {
			if h.attachment != nil {
				h.owner.pool.mu.Lock()
				delete(h.owner.sessions, h.attachment.ID)
				h.owner.pool.mu.Unlock()
			}
		}()
		if h.attachment != nil {
			if err := h.attachment.Close(); err != nil {
				panic(fmt.Sprintf("executor death was not confirmed; shared memory cannot be reclaimed: %v", err))
			}
			<-h.done // Join transport observers after Binder has confirmed death.
			<-h.reclaimDone
			s.syscallThreadMu.Lock()
			h.attachment.CloseFiles()
			s.syscallThreadMu.Unlock()
		}
		for _, thread := range s.sysmsgThreads {
			thread.unmapStackFromSentry()
			s.memoryFile.DecRef(thread.stackRange)
		}
		for _, region := range h.shared {
			hostsyscall.RawSyscallErrno(unix.SYS_MUNMAP, region.sentry, uintptr(region.file.Length()), 0)
			s.memoryFile.DecRef(region.file)
		}
		if t := s.syscallThread; t != nil {
			if t.sentryAddr != 0 {
				hostsyscall.RawSyscallErrno(unix.SYS_MUNMAP, t.sentryAddr, syscallThreadMessageSize, 0)
			}
			if h.bootstrapUnconfirmed {
				h.owner.retainMemoryFile.Store(true)
			} else {
				s.memoryFile.DecRef(t.stackRange)
			}
		}
	})
}

// Preserve upstream target selection; hosted endpoints retain kernel PID identities.
func (t *thread) hostSignal(signo unix.Signal) error {
	if t.host == nil {
		return unix.Tgkill(int(t.tgid), int(t.tid), signo)
	}
	var err error
	switch signo {
	case unix.SIGCHLD:
		err = t.host.attachment.Interrupt(t.sysmsgStackID)
	case unix.SIGKILL:
		err = t.host.attachment.Kill()
	default:
		return unix.EINVAL
	}
	if err != nil && !t.host.alive() {
		return unix.ESRCH
	}
	return err
}

// TrimHostedIdle leaves the platform open and never takes an active subprocess.
func (p *Systrap) TrimHostedIdle() {
	if p.stubHost == nil {
		return
	}
	h := p.stubHost
	h.pool.mu.Lock()
	idle := h.pool.available
	h.pool.available = nil
	h.pool.mu.Unlock()
	for _, s := range idle {
		s.disposeHosted()
	}
}

// HostedExecutorUsage is a management snapshot of private host lifecycle state.
func (p *Systrap) HostedExecutorUsage() map[string]hostedpb.ExecutorPhase {
	result := make(map[string]hostedpb.ExecutorPhase)
	if p.stubHost == nil {
		return result
	}
	h := p.stubHost
	h.pool.mu.Lock()
	defer h.pool.mu.Unlock()
	for id, session := range h.sessions {
		result[id] = executorPhase(session.phase.Load()).proto()
	}
	return result
}
