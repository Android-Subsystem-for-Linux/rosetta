//go:build android && arm64

package systrap

import (
	"fmt"
	"net"
	"os"
	"unsafe"

	"golang.org/x/sys/unix"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"github.com/LukeXeon/rosetta/core/pkg/workers/fdcourier"
)

// androidShared 只改变 systrap 三块共享内存的宿主装配方式。
// queue、ThreadContext 和 syscallThread 消息的字节布局仍来自上游。
type androidShared struct {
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

func newAndroidShared() (shared *androidShared, result error) {
	shared = &androidShared{queueFD: -1, contextsFD: -1, syscallFD: -1, courierFD: -1}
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
	return shared, nil
}

func (s *androidShared) threadContext(id uint64) *sysmsg.ThreadContext {
	return (*sysmsg.ThreadContext)(unsafe.Pointer(s.contexts + uintptr(id)*sysmsg.AllocatedSizeofThreadContextStruct))
}

func (s *androidShared) close() {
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
}
