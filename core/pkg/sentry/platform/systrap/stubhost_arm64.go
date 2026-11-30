//go:build arm64

package systrap

import (
	"context"
	"errors"
	"fmt"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unsafe"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	hostedfiles "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/files"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap/usertrap"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/hostsyscall"
	"gvisor.dev/gvisor/pkg/log"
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
	// 自适应空闲池：active/peak 跟随本容器的实际并发，idleAt/sweep 负责
	// 空闲回收。全部字段受 pool.mu 保护。
	active   int
	peak     int
	sweepGen int
	sweep    *time.Timer
	// retire/retireDone 是串行退役队列：归还时的超额实例在这里异步退役，
	// 避免在 Release 调用线程上同步等待 Binder 死亡。
	retire     chan *subprocess
	retireDone chan struct{}
}

// fetch follows the upstream available-list/refcount semantics. The list is
// private to this hosted platform, so an executor never changes container identity.
func (h *stubHost) fetch(disablePatching bool) (*subprocess, error) {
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
			s.subprocessRefs.InitRefs()
			s.usertrap = usertrap.New(disablePatching)
			h.acquireLocked(s)
			h.pool.mu.Unlock()
			return s, nil
		}
		h.pool.mu.Unlock()
		s.disposeHosted()
	}
}

// acquireLocked 记录一次借出：active/peak 跟随真实并发，并取消当前空闲周期。
// 调用方须持有 pool.mu。
func (h *stubHost) acquireLocked(s *subprocess) {
	h.active++
	if h.active > h.peak {
		h.peak = h.active
	}
	s.host.counted = true
	s.host.phase.Store(uint32(executorActive))
	if h.sweep != nil {
		h.sweep.Stop()
		h.sweep = nil
		h.sweepGen++
	}
}

func (h *stubHost) put(s *subprocess) bool {
	h.pool.mu.Lock()
	defer h.pool.mu.Unlock()
	// 计数放在所有出口之前：借出期间死亡的实例也必须归还名额。
	if s.host.counted {
		s.host.counted = false
		if h.active > 0 {
			h.active--
		}
	}
	if h.closing || !s.alive() || !s.host.initialized.Load() {
		return false
	}
	s.host.phase.Store(uint32(executorIdle))
	// 归还时按当前并发目标裁剪，超额的交给串行退役队列。
	if len(h.pool.available) >= h.idleTarget() {
		return false
	}
	s.host.resetProcessName()
	s.host.idleAt = time.Now()
	h.pool.available = append(h.pool.available, s)
	h.scheduleIdleSweepLocked()
	return true
}

// idleTarget 是空闲池的保留数量：并发峰值的一半（向上取整），至少 1 个、至多 4 个。
// 向上取整使单父进程串行 fork+exec（execve 建新 MM 时尚未释放旧 MM，peak=3）
// 保留 2 个空闲实例，避免每次子进程退出退役后下次 execve 再次经 AMS 创建。
// 峰值只反映本容器的真实并发，空闲周期结束后由 sweepIdle 衰减或归零。
func (h *stubHost) idleTarget() int {
	keep := (h.peak + 1) / 2
	if keep < minIdleExecutors {
		keep = minIdleExecutors
	}
	if keep > maxIdleExecutors {
		keep = maxIdleExecutors
	}
	return keep
}

// scheduleIdleSweepLocked 为当前空闲周期挂一个回收定时器，调用方须持有 pool.mu。
// generation 让过期回调在抢到锁后直接放弃，不会误清别的定时器。
func (h *stubHost) scheduleIdleSweepLocked() {
	if h.sweep != nil {
		return
	}
	h.sweepGen++
	gen := h.sweepGen
	h.sweep = time.AfterFunc(idleExecutorTTL, func() { h.sweepIdle(gen) })
}

// sweepIdle 按实例空龄回收：满一个 TTL 的退役，但最热的实例保留到两个 TTL；
// 全部超过两个 TTL 时清空并把峰值归零。有借出时峰值按当前并发衰减。
func (h *stubHost) sweepIdle(gen int) {
	h.pool.mu.Lock()
	if gen != h.sweepGen {
		h.pool.mu.Unlock()
		return
	}
	h.sweep = nil
	if h.closing || len(h.pool.available) == 0 {
		h.pool.mu.Unlock()
		return
	}
	if h.active > 0 {
		if h.active > h.peak/2 {
			h.peak = h.active
		} else {
			h.peak /= 2
		}
		h.scheduleIdleSweepLocked()
		h.pool.mu.Unlock()
		return
	}
	now := time.Now()
	last := len(h.pool.available) - 1
	kept := make([]*subprocess, 0, len(h.pool.available))
	var retire []*subprocess
	for i, s := range h.pool.available {
		age := now.Sub(s.host.idleAt)
		// 尾部是最近归还的实例，至少留到第二个 TTL。
		if i == last && age < 2*idleExecutorTTL {
			kept = append(kept, s)
			continue
		}
		if age >= idleExecutorTTL {
			retire = append(retire, s)
			continue
		}
		kept = append(kept, s)
	}
	h.pool.available = kept
	if len(kept) == 0 {
		h.peak = 0
	} else {
		h.scheduleIdleSweepLocked()
	}
	h.pool.mu.Unlock()
	for _, s := range retire {
		h.enqueueRetire(s)
	}
}

// enqueueRetire 把实例交给串行退役队列，避免在归还线程上同步等待 Binder。
// 队列未创建或已满时退回同步退役。
func (h *stubHost) enqueueRetire(s *subprocess) {
	h.pool.mu.Lock()
	ch := h.retire
	h.pool.mu.Unlock()
	if ch == nil {
		s.disposeHosted()
		return
	}
	select {
	case ch <- s:
	default:
		s.disposeHosted()
	}
}

func (h *stubHost) retireLoop(ch <-chan *subprocess, done chan<- struct{}) {
	defer close(done)
	for s := range ch {
		func() {
			defer func() {
				if r := recover(); r != nil {
					// Binder 死亡未确认时不能回收共享内存，保留到进程退出。
					h.retainMemoryFile.Store(true)
					log.Warningf("executor 退役失败，保留 MemoryFile: %v", r)
				}
			}()
			s.disposeHosted()
		}()
	}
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
	h.sweepGen++
	if h.sweep != nil {
		h.sweep.Stop()
		h.sweep = nil
	}
	idle := h.pool.available
	h.pool.available = nil
	ch, done := h.retire, h.retireDone
	h.retire, h.retireDone = nil, nil
	h.pool.mu.Unlock()
	for _, s := range idle {
		s.disposeHosted()
	}
	// 关闭退役队列，等在途实例完成退役后才销毁 MemoryFile。
	if ch != nil {
		close(ch)
		<-done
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

// 空闲池的自适应边界：保留量跟随并发峰值，空闲时长按实例空龄分两级回收。
const (
	minIdleExecutors = 1
	maxIdleExecutors = 4
	idleExecutorTTL  = 45 * time.Second
	retireQueueDepth = 64
)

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
	// counted 表示本次借出已计入 owner.active；idleAt 是归还进池的时刻。
	// 两者都受 owner.pool.mu 保护。
	counted     bool
	idleAt      time.Time
	reclaimWake chan struct{}
	reclaimDone chan struct{}

	// nameMu protects the ordered groups sharing this address space and the
	// latest diagnostic title. It is never held across a D-Bus call.
	nameMu      sync.Mutex
	nameGroups  []processGroupName
	desiredName string
	nameWake    chan struct{}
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
	stub := &stubHost{host: host, sessions: make(map[string]*stubSession)}
	stub.retire = make(chan *subprocess, retireQueueDepth)
	stub.retireDone = make(chan struct{})
	go stub.retireLoop(stub.retire, stub.retireDone)
	return &Systrap{UseHostGlobalMemoryBarrier: platform.UseHostGlobalMemoryBarrier{MemBarrier: memBarrier},
		memoryFile: memory, stubHost: stub}, nil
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

func (p *Systrap) newHostedSubprocess(disablePatching bool) (result *subprocess, resultErr error) {
	if available, err := p.stubHost.fetch(disablePatching); err != nil || available != nil {
		return available, err
	}
	s := &subprocess{
		faultedContexts:   make(map[*platformContext]struct{}),
		sysmsgStackPool:   pool.Pool{Start: 0, Limit: uint64(maxChildThreads)},
		threadContextPool: pool.Pool{Start: 0, Limit: maxGuestContexts}, memoryFile: p.memoryFile,
		sysmsgThreads: make(map[uint32]*sysmsgThread), usertrap: usertrap.New(disablePatching),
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
		reclaimWake: make(chan struct{}, 1), reclaimDone: make(chan struct{}),
		desiredName: idleProcessName, nameWake: make(chan struct{}, 1)}
	s.host = h
	// syscall 消息仍从上游 memoryFile 分配,布局和 futex 序号不变。
	id, ok := s.sysmsgStackPool.Get()
	if !ok {
		panic("缺少 syscall 共享栈句柄")
	}
	fr, err := s.memoryFile.Allocate(uint64(syscallThreadMessageSize), pgalloc.AllocOpts{Kind: usage.System, Dir: pgalloc.TopDown})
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
	p.stubHost.pool.mu.Lock()
	p.stubHost.acquireLocked(s)
	p.stubHost.pool.mu.Unlock()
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
	publishedName := idleProcessName
	for {
		select {
		case <-h.done:
			return
		case <-h.reclaimWake:
		case <-age.C:
		case <-h.attachment.SnapshotChanged():
		case <-h.nameWake:
			h.nameMu.Lock()
			name := h.desiredName
			h.nameMu.Unlock()
			if name != publishedName {
				if err := h.attachment.SetProcessName(name); err != nil {
					log.Warningf("executor %s process name %q: %v", h.attachment.ID, name, err)
				} else {
					publishedName = name
				}
			}
			continue
		}
		h.subprocess.syscallThreadMu.Lock()
		if h.alive() {
			h.attachment.ApplyPendingPressure()
			if err := h.attachment.ReclaimFiles(false); err != nil {
				h.attachment.Revoke()
			}
		}
		h.subprocess.syscallThreadMu.Unlock()
	}
}


// idleProcessName is the Linux idle-task name without a CPU suffix: an
// executor is not tied to a CPU.
const idleProcessName = "swapper"

type processGroupName struct {
	id   uint64
	name string
}

var _ platform.ProcessNameObserver = (*subprocess)(nil)

// RegisterProcessName retains the first group as the address space's
// representative. CLONE_VM/vfork children do not displace that group.
func (s *subprocess) RegisterProcessName(groupID uint64, name string) {
	if s.host != nil {
		s.host.updateProcessName(groupID, name, false)
	}
}

// SetProcessName updates a group leader's comm, not a guest thread name.
func (s *subprocess) SetProcessName(groupID uint64, name string) {
	if s.host != nil {
		s.host.updateProcessName(groupID, name, true)
	}
}

// RemoveProcessName is called before the task drops its live MM reference.
func (s *subprocess) RemoveProcessName(groupID uint64) {
	h := s.host
	if h == nil {
		return
	}
	h.nameMu.Lock()
	defer h.nameMu.Unlock()
	for i, group := range h.nameGroups {
		if group.id != groupID {
			continue
		}
		copy(h.nameGroups[i:], h.nameGroups[i+1:])
		h.nameGroups[len(h.nameGroups)-1] = processGroupName{}
		h.nameGroups = h.nameGroups[:len(h.nameGroups)-1]
		if i == 0 && len(h.nameGroups) > 0 {
			h.setDesiredNameLocked(h.nameGroups[0].name)
		}
		return
	}
	// With no remaining group, keep the last title until actual idle.
}

func (h *stubSession) updateProcessName(groupID uint64, name string, replace bool) {
	if end := strings.IndexByte(name, 0); end >= 0 {
		name = name[:end]
	}
	if len(name) >= linux.TASK_COMM_LEN {
		name = name[:linux.TASK_COMM_LEN-1]
	}
	h.nameMu.Lock()
	defer h.nameMu.Unlock()
	for i, group := range h.nameGroups {
		if group.id != groupID {
			continue
		}
		if replace {
			h.nameGroups[i].name = name
			if i == 0 {
				h.setDesiredNameLocked(name)
			}
		}
		return
	}
	h.nameGroups = append(h.nameGroups, processGroupName{id: groupID, name: name})
	if len(h.nameGroups) == 1 {
		h.setDesiredNameLocked(name)
	}
}

func (h *stubSession) setDesiredNameLocked(name string) {
	if h.desiredName == name {
		return
	}
	h.desiredName = name
	select {
	case h.nameWake <- struct{}{}:
	default:
	}
}

func (h *stubSession) resetProcessName() {
	h.nameMu.Lock()
	defer h.nameMu.Unlock()
	clear(h.nameGroups)
	h.nameGroups = h.nameGroups[:0]
	h.setDesiredNameLocked(idleProcessName)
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
	s.host.owner.enqueueRetire(s)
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
	h.sweepGen++
	if h.sweep != nil {
		h.sweep.Stop()
		h.sweep = nil
	}
	idle := h.pool.available
	h.pool.available = nil
	// trim 只回收空闲实例，峰值收敛到仍然活跃的并发。
	h.peak = h.active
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
