//go:build (android || linux) && arm64

package systrap

import (
	"slices"
	"gvisor.dev/gvisor/pkg/log"
	"sync/atomic"
	"fmt"
	"net"
	"os"
	"sync"
	"unsafe"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"github.com/LukeXeon/rosetta/core/pkg/workers/fdcourier"
)

// workerShared 只改变 systrap 三块共享内存的宿主装配方式。
// queue、ThreadContext 和 syscallThread 消息的字节布局仍来自上游。
type workerShared struct {
	mapMu      sync.Mutex // FD 投递与原版 syscallThread 请求必须保持同序。
	closed     bool
	guestLo    uint64
	guestHi    uint64
	queueFD    int
	contextsFD int
	syscallFD  int
	courierFD  int // 交给具体 executor 的 socket 端，Attach 后关闭本地引用。

	queueMap    []byte
	contextsMap []byte
	syscallMap  []byte
	queue       *contextQueue
	contexts    uintptr
	syscall     *syscallThread
	courierConn *net.UnixConn
	courier     *fdcourier.Sender
}

// bindWindow 只在 AttachAddressSpace 成功后、发布该地址空间前调用。
func (s *workerShared) bindWindow(lo, hi uint64) error {
	s.mapMu.Lock()
	defer s.mapMu.Unlock()
	if s.closed || s.guestHi != 0 || lo >= hi || lo%hostarch.PageSize != 0 || hi%hostarch.PageSize != 0 {
		return fmt.Errorf("systrap: worker 客体地址窗非法或重复绑定")
	}
	s.guestLo, s.guestHi = lo, hi
	// AttachAddressSpace 已确认 worker 持有独立引用。关闭 sentry 的
	// 对端副本后，worker 退出能正确让有序发送端看到断线。
	if s.courierFD >= 0 {
		_ = unix.Close(s.courierFD)
		s.courierFD = -1
	}
	return nil
}

func (s *workerShared) validRange(addr, length uint64) bool {
	end, overflow := addr+length, addr+length < addr
	return !overflow && length != 0 && addr%hostarch.PageSize == 0 &&
		length%hostarch.PageSize == 0 && addr >= s.guestLo && end <= s.guestHi
}

// mapFileFD 保留原版 syscallThread 请求/回复页和 MapFile 的 MAP_SHARED
// 语义；只有跨进程的 FD 表接缝换成同 UID 有序 SCM_RIGHTS。
func (s *workerShared) mapFileFD(addr, length uint64, fd int, offset uint64, prot int, precommit bool) error {
	s.mapMu.Lock()
	defer s.mapMu.Unlock()
	if s.closed || s.guestHi == 0 || !s.validRange(addr, length) || fd < 0 ||
		offset%hostarch.PageSize != 0 || s.courier == nil {
		return fmt.Errorf("systrap: 文件映射参数非法")
	}
	flags := unix.MAP_SHARED | unix.MAP_FIXED
	if precommit {
		flags |= unix.MAP_POPULATE
	}
	if err := s.courier.Send(fd); err != nil {
		return fmt.Errorf("systrap: 发送映射 FD: %w", err)
	}
	mapped, err := s.syscall.syscall(unix.SYS_MMAP,
		arch.SyscallArgument{Value: uintptr(addr)},
		arch.SyscallArgument{Value: uintptr(length)},
		arch.SyscallArgument{Value: uintptr(prot)},
		arch.SyscallArgument{Value: uintptr(flags)},
		arch.SyscallArgument{Value: uintptr(fd)},
		arch.SyscallArgument{Value: uintptr(offset)})
	if err != nil {
		return fmt.Errorf("systrap: worker 文件映射: %w", err)
	}
	if mapped != uintptr(addr) {
		return fmt.Errorf("systrap: worker 文件映射返回地址 %#x，期望 %#x", mapped, addr)
	}
	mapCalls.Add(1)
	mapBytes.Add(int64(length))
	return nil
}

func (s *workerShared) unmap(addr, length uint64) error {
	s.mapMu.Lock()
	defer s.mapMu.Unlock()
	if s.closed || s.guestHi == 0 || !s.validRange(addr, length) {
		return fmt.Errorf("systrap: 解除映射范围非法")
	}
	_, err := s.syscall.syscall(unix.SYS_MUNMAP,
		arch.SyscallArgument{Value: uintptr(addr)},
		arch.SyscallArgument{Value: uintptr(length)})
	return err
}

// mapCalls/mapBytes 是地址空间存活期的映射流量台账,随 closeResources 汇总。
// 常驻低开销(每次 MapFile 两次原子加);用于缺页处理放大比的口径验证。
var (
	mapCalls atomic.Int64
	mapBytes atomic.Int64
)

// MapTrafficSnapshot 返回(调用次数, 总字节)并清零(随容器生命周期读一次)。
func MapTrafficSnapshot() (int64, int64) {
	return mapCalls.Swap(0), mapBytes.Swap(0)
}

func newSharedMemfd(name string, size int) (int, []byte, error) {
	fd, err := unix.MemfdCreate(name, unix.MFD_CLOEXEC)
	if err != nil {
		return -1, nil, err
	}
	if err := unix.Ftruncate(fd, int64(size)); err != nil {
		_ = unix.Close(fd)
		return -1, nil, err
	}
	mapping, err := unix.Mmap(fd, 0, size, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = unix.Close(fd)
		return -1, nil, err
	}
	return fd, mapping, nil
}

// 存活队列注册表(挂起排查用;条目随 shared.close 摘除)。
var liveQueues struct {
	mu sync.Mutex
	qs []*contextQueue
}

// DumpQueues 把每个存活队列的台账写进 log(SIGUSR2 转储通道调用)。
func DumpQueues() {
	liveQueues.mu.Lock()
	defer liveQueues.mu.Unlock()
	for i, q := range liveQueues.qs {
		log.Warningf("systrap: 队列[%d] start=%d end=%d active=%d spinning=%d toWakeup=%d activeCtx=%d awakeCtx=%d",
			i,
			atomic.LoadUint32(&q.start), atomic.LoadUint32(&q.end),
			atomic.LoadUint32(&q.numActiveThreads), atomic.LoadUint32(&q.numSpinningThreads),
			atomic.LoadUint32(&q.numThreadsToWakeup), atomic.LoadUint32(&q.numActiveContexts),
			atomic.LoadUint32(&q.numAwakeContexts))
	}
}

func newWorkerShared() (shared *workerShared, result error) {
	shared = &workerShared{queueFD: -1, contextsFD: -1, syscallFD: -1, courierFD: -1}
	owner := shared
	defer func() {
		if result != nil {
			owner.close()
		}
	}()
	shared.queueFD, shared.queueMap, result = newSharedMemfd("rosetta-systrap-queue", int(unsafe.Sizeof(contextQueue{})))
	if result != nil {
		return nil, result
	}
	contextBytes := int(sysmsg.AllocatedSizeofThreadContextStruct) * (maxGuestContexts + 1)
	shared.contextsFD, shared.contextsMap, result = newSharedMemfd("rosetta-systrap-contexts", contextBytes)
	if result != nil {
		return nil, result
	}
	shared.syscallFD, shared.syscallMap, result = newSharedMemfd("rosetta-systrap-syscall", int(syscallThreadMessageSize))
	if result != nil {
		return nil, result
	}
	shared.queue = (*contextQueue)(unsafe.Pointer(&shared.queueMap[0]))
	shared.queue.init()
	shared.contexts = uintptr(unsafe.Pointer(&shared.contextsMap[0]))
	shared.syscall = &syscallThread{}
	shared.syscall.initRequestReplyAddresses(uintptr(unsafe.Pointer(&shared.syscallMap[0])))

	sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		result = err
		return nil, result
	}
	shared.courierFD = sockets[1]
	file := os.NewFile(uintptr(sockets[0]), "rosetta-map-fd")
	conn, err := net.FileConn(file)
	_ = file.Close() // FileConn 持有新的 FD 引用。
	if err != nil {
		result = err
		return nil, result
	}
	unixConn, ok := conn.(*net.UnixConn)
	if !ok {
		_ = conn.Close()
		result = fmt.Errorf("systrap: 有序 FD 通道不是 Unix socket")
		return nil, result
	}
	shared.courierConn = unixConn
	shared.courier = fdcourier.NewSender(unixConn)
	liveQueues.mu.Lock()
	liveQueues.qs = append(liveQueues.qs, shared.queue)
	liveQueues.mu.Unlock()
	return shared, nil
}

func (s *workerShared) threadContext(id uint64) *sysmsg.ThreadContext {
	return (*sysmsg.ThreadContext)(unsafe.Pointer(s.contexts + uintptr(id)*sysmsg.AllocatedSizeofThreadContextStruct))
}

func (s *workerShared) close() {
	s.mapMu.Lock()
	defer s.mapMu.Unlock()
	if s.closed {
		return
	}
	s.closed = true
	if s.courierConn != nil {
		_ = s.courierConn.Close()
		s.courierConn = nil
	}
	if s.courierFD >= 0 {
		_ = unix.Close(s.courierFD)
		s.courierFD = -1
	}
	if s.queueMap != nil {
		_ = unix.Munmap(s.queueMap)
		s.queueMap = nil
	}
	if s.contextsMap != nil {
		_ = unix.Munmap(s.contextsMap)
		s.contextsMap = nil
	}
	if s.syscallMap != nil {
		_ = unix.Munmap(s.syscallMap)
		s.syscallMap = nil
	}
	for _, fd := range []int{s.queueFD, s.contextsFD, s.syscallFD} {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
	}
	s.queueFD, s.contextsFD, s.syscallFD = -1, -1, -1
	liveQueues.mu.Lock()
	liveQueues.qs = slices.DeleteFunc(liveQueues.qs, func(q *contextQueue) bool { return q == s.queue })
	liveQueues.mu.Unlock()
}
