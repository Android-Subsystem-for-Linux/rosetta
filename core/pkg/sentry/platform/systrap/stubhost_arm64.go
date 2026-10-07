//go:build arm64

package systrap

import (
	"context"
	"errors"
	"fmt"
	"runtime"
	"sync"
	"sync/atomic"
	"unsafe"

	"github.com/LukeXeon/rosetta/core/pkg/androidapi"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/usertrap"
	workerhost "github.com/LukeXeon/rosetta/core/pkg/workers/host"
	"github.com/LukeXeon/rosetta/core/pkg/workers/proxy"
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

// S1–S6 只描述宿主进程与上游 stub 之间的结构差异。共享消息、队列、
// Context、调度及真实 TID 中断均走上游实现。
type stubHost struct{ host *workerhost.Host }

func (h *stubHost) capacity() uint64 { return h.host.LogicalCapacity() }

type sharedRegion struct {
	file   memmap.FileRange
	sentry uintptr
}
type stubSession struct {
	subprocess  *subprocess
	attachment  *workerhost.Attachment
	done        chan struct{}
	initialized atomic.Bool
	deadOnce    sync.Once
	shared      []sharedRegion
}

// NewHosted 不预拉进程、不创建 source、不进入进程池。首个真正的地址
// 空间先向执行端学习容量,MM 随后才读取 MaxUserAddress 建立布局。
func NewHosted(opts platform.Options, host *workerhost.Host, nativeThreads int, maximum hostarch.Addr) (*Systrap, error) {
	if host == nil || nativeThreads < 1 || nativeThreads > 128 || maximum != 0 {
		return nil, fmt.Errorf("systrap: 宿主或线程参数非法;容量必须由真实执行端承诺")
	}
	configureSystrapAddressSpace()
	archState.Init()
	maxSysmsgThreads = nativeThreads
	maxChildThreads = nativeThreads + 1
	disableSyscallPatching = true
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
	// Android 8/9 blocks even the QUERY syscall with SIGSYS. Use the original
	// platform capability=false path; execution code sync remains in a64shim.
	var memBarrier hostmm.HostMemBarrier
	if androidapi.MembarrierAllowed() {
		memBarrier = <-hostmm.Probe(false)
	}
	return &Systrap{UseHostGlobalMemoryBarrier: platform.UseHostGlobalMemoryBarrier{MemBarrier: memBarrier},
		memoryFile: memory, stubHost: &stubHost{host: host}}, nil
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
	s := &subprocess{
		faultedContexts:   make(map[*platformContext]struct{}),
		sysmsgStackPool:   pool.Pool{Start: 0, Limit: uint64(maxChildThreads)},
		threadContextPool: pool.Pool{Start: 0, Limit: maxGuestContexts}, memoryFile: p.memoryFile,
		sysmsgThreads: make(map[uint32]*sysmsgThread), usertrap: usertrap.New(),
	}
	s.InitRefs()
	defer func() {
		if resultErr != nil {
			s.DecRef(s.release)
			var contextErr *platform.ContextError
			if !errors.As(resultErr, &contextErr) {
				resultErr = &platform.ContextError{Err: resultErr, Errno: unix.EAGAIN}
			}
		}
	}()
	h := &stubSession{subprocess: s, done: make(chan struct{})}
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
	config := &proxy.ExecutorConfig{
		MinimumCapacity: int64(p.stubHost.capacity()), StubStart: int64(stubStart), StubEnd: int64(stubEnd),
		ContextQueue: int64(stubContextQueueRegion), ContextRegion: int64(stubContextRegion), SpinningQueue: int64(stubSpinningThreadQueueAddr),
		SysmsgStack: int64(stubSysmsgStack), PerThreadMemory: sysmsg.PerThreadMemSize, SharedStackOffset: sysmsg.PerThreadSharedStackOffset,
		MessageOffset: sysmsg.MsgOffsetFromSharedStack, SyscallFileOffset: int64(fr.Start), SyscallStubAddress: int64(t.stubAddr),
		MemoryFileID: int64(s.memoryFile.FD()), DeepSleepTicks: int64(deepSleepTimeout), MaximumThreads: int64(maxChildThreads),
		HWCap1: int64(features.AllowedHWCap1()), HWCap2: int64(features.AllowedHWCap2()),
		ThreadPriority: int64(sysmsgThreadPriority),
	}
	attachment, err := p.stubHost.host.Attach(context.Background(), config, s.memoryFile.FD())
	if err != nil {
		return nil, &platform.ContextError{Err: err, Errno: unix.EAGAIN}
	}
	h.attachment = attachment
	t.thread.tgid = attachment.PID
	t.thread.tid = attachment.SyscallTID
	go h.watch()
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
	return s, nil
}

func (h *stubSession) markDead() {
	h.deadOnce.Do(func() {
		s := h.subprocess
		s.dead.Store(true)
		if s.syscallThread != nil && s.syscallThread.sentryMessage != nil {
			// 同时改变 futex 值,封住"检查 dead 后、入睡前"的丢唤醒窗口。
			atomic.AddUint32(&s.syscallThread.sentryMessage.state, 1)
			futexWakeUint32(&s.syscallThread.sentryMessage.state)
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

// FD 由 native D-Bus 接管后，提交原版 syscallThread 消息。
// 调用方持有原版 syscallThreadMu，映射请求和 FD 一一对应。
func (h *stubSession) syscall(t *syscallThread, number uintptr, args ...arch.SyscallArgument) (uintptr, error) {
	if !h.alive() {
		return 0, errDeadSubprocess
	}
	message := t.sentryMessage
	if number == unix.SYS_MMAP && len(args) >= 5 && args[3].Value&unix.MAP_ANONYMOUS == 0 && int(args[4].Value) != h.subprocess.memoryFile.FD() {
		if err := h.attachment.DeliverMappingFD(uint64(args[4].Value), int(args[4].Value)); err != nil {
			if !h.alive() {
				return 0, errDeadSubprocess
			}
			return 0, err
		}
	}
	message.sysno = uint64(number)
	for index := range message.args {
		message.args[index] = 0
		if index < len(args) {
			message.args[index] = uint64(args[index].Value)
		}
	}
	sequence := atomic.AddUint32(&message.state, 1)
	if err := futexWakeUint32(&message.state); err != nil {
		return 0, err
	}
	for {
		if h.subprocess.dead.Load() {
			return 0, errDeadSubprocess
		}
		_, _, errno := unix.Syscall6(unix.SYS_FUTEX, uintptr(unsafe.Pointer(&message.state)), linux.FUTEX_WAIT, uintptr(sequence), 0, 0, 0)
		if h.subprocess.dead.Load() {
			return 0, errDeadSubprocess
		}
		if errno == 0 {
			break
		}
		if errno != unix.EINTR && errno != unix.EAGAIN {
			return 0, fmt.Errorf("syscall 消息等待: %w", errno)
		}
	}
	value := uintptr(t.stubMessage.ret)
	if errno := -value; errno > 0 && errno < maxErrno {
		return 0, unix.Errno(errno)
	}
	return value, nil
}

func (s *subprocess) trackSharedRegion(fr memmap.FileRange, sentry uintptr) {
	if s.host != nil {
		s.host.shared = append(s.host.shared, sharedRegion{file: fr, sentry: sentry})
	}
}

func (s *subprocess) releaseHosted() {
	h := s.host
	if h.attachment != nil {
		_ = h.attachment.Close()
		<-h.done // D-Bus 关闭确认执行端停止，再回收 memoryFile 分配。
		h.attachment.CloseControl()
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
		s.memoryFile.DecRef(t.stackRange)
	}
}

// isolated 已授权宿主信号接缝;不改变中断目标和共享协议。
func (h *stubSession) tgkill(tgid, tid, signo int32) error {
	err := h.attachment.Tgkill(tgid, tid, signo)
	if err != nil && !h.alive() {
		return unix.ESRCH
	}
	return err
}

// 调用点在原版目标选择之后;这里只替换原宿主 tgkill。
func (t *thread) hostSignal(signo unix.Signal) error {
	if t.host != nil {
		return t.host.tgkill(t.tgid, t.tid, int32(signo))
	}
	return unix.Tgkill(int(t.tgid), int(t.tid), signo)
}
