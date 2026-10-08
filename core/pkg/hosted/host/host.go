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
	"path/filepath"
	"runtime"
	"strings"
	"sync"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/cache"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/control"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/memutil"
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
	cache     *cache.Store
	resources assets.Resources

	mu           sync.Mutex
	session      proxy.SentryHostProxy
	platform     proxy.HostPlatformProxy
	limit        uint64
	memoryRoot   string
	memoryLock   string
	backendKnown bool
	diskBacked   bool
}

// GoferSource 是一个文件服务挂载源(根或 bind;对齐 AIDL MountSpec)。
type GoferSource struct {
	Path     string `json:"path"`
	ReadOnly bool   `json:"readOnly"`
	HostUDS  string `json:"hostUDS"`
	HostFifo string `json:"hostFifo"`
}

func New(containerID, cacheRoot, dbFile string, session proxy.SentryHostProxy, platform proxy.HostPlatformProxy, backend int, resources assets.Resources) (*Host, error) {
	if resources == nil || containerID == "" || session == nil || platform == nil || backend < -1 || backend > 1 {
		return nil, fmt.Errorf("host: 容器或 session 缺失")
	}
	store, err := cache.Open(dbFile, cacheRoot, containerID)
	if err != nil {
		log.Warningf("sentry: native cache unavailable: %v", err)
	}
	return &Host{session: session, platform: platform, cache: store, resources: resources, memoryRoot: filepath.Join(cacheRoot, "memory"), memoryLock: filepath.Join(filepath.Dir(dbFile), "memory-file.lock"), backendKnown: backend >= 0, diskBacked: backend == 1}, nil
}

func (h *Host) backingFile(name string, disk bool) (*os.File, error) {
	if !disk {
		fd, err := memutil.CreateMemFD(name, linux.MFD_CLOEXEC)
		if err != nil {
			return nil, err
		}
		return os.NewFile(uintptr(fd), name), nil
	}
	if err := os.MkdirAll(h.memoryRoot, 0700); err != nil {
		return nil, err
	}
	fd, err := unix.Open(h.memoryRoot, unix.O_TMPFILE|unix.O_RDWR|unix.O_CLOEXEC|unix.O_EXCL, 0600)
	if err == nil {
		return os.NewFile(uintptr(fd), name), nil
	}
	if !h.anonymousFileUnsupported(err) {
		return nil, err
	}
	return h.namedBackingFile(name)
}

func (h *Host) anonymousFileUnsupported(err error) bool {
	if errors.Is(err, unix.EOPNOTSUPP) || errors.Is(err, unix.EINVAL) {
		return true // Flags and mode are fixed and valid; no per-call parameters.
	}
	if errors.Is(err, unix.EISDIR) || errors.Is(err, unix.ENOENT) {
		info, statErr := os.Stat(h.memoryRoot)
		return statErr == nil && info.IsDir()
	}
	return false
}

// namedBackingFile and Kotlin MemoryFiles share this lock and exact filename
// patterns. Nothing still named may leave the lock or be handed to an executor.
func (h *Host) namedBackingFile(name string) (*os.File, error) {
	lock, err := unix.Open(h.memoryLock, unix.O_CREAT|unix.O_RDWR|unix.O_CLOEXEC|unix.O_NOFOLLOW, 0600)
	if err != nil {
		return nil, err
	}
	defer func() { _ = unix.Close(lock) }()
	for {
		err = unix.Flock(lock, unix.LOCK_EX)
		if !errors.Is(err, unix.EINTR) {
			break
		}
	}
	if err != nil {
		return nil, err
	}
	if err := h.cleanMemoryResiduals(); err != nil {
		return nil, err
	}
	file, err := os.CreateTemp(h.memoryRoot, "."+name+"-")
	if err != nil {
		return nil, err
	}
	if err := os.Remove(file.Name()); err != nil {
		_ = file.Close()
		return nil, err
	}
	return file, nil
}

// Call only with memoryLock held. Unlink never follows entries or removes dirs.
func (h *Host) cleanMemoryResiduals() error {
	cacheRoot := filepath.Dir(h.memoryRoot)
	for _, directory := range []string{h.memoryRoot, cacheRoot} {
		entries, err := os.ReadDir(directory)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return err
		}
		for _, entry := range entries {
			name := entry.Name()
			owned := strings.HasPrefix(name, ".rosetta-sentry-memory-") || strings.HasPrefix(name, ".systrap-memory-")
			if directory == cacheRoot {
				owned = strings.HasPrefix(name, "shared-probe-") && strings.HasSuffix(name, ".tmp")
			}
			if owned {
				if err := unix.Unlink(filepath.Join(directory, name)); err != nil && !errors.Is(err, unix.ENOENT) {
					return err
				}
			}
		}
	}
	return nil
}

// SelectMemoryBackend supplies a normal-process memfd only when bootstrap has
// no cached capability. The global operation owns its isolated receiver lifetime.
func (h *Host) SelectMemoryBackend() error {
	h.mu.Lock()
	if h.backendKnown {
		h.mu.Unlock()
		return nil
	}
	platform := h.platform
	h.mu.Unlock()
	file, err := h.backingFile("memory-probe", false)
	if err != nil {
		return err
	}
	defer func() { _ = file.Close() }()
	if err := file.Truncate(4096); err != nil {
		return err
	}
	if _, err := file.WriteAt([]byte{0x4d, 0}, 0); err != nil {
		return err
	}
	backend, err := platform.ResolveMemoryBackend(int64(file.Fd()))
	if err != nil {
		return err
	}
	if backend != 0 && backend != 1 {
		return fmt.Errorf("invalid memory backend %d", backend)
	}
	h.mu.Lock()
	h.diskBacked, h.backendKnown = backend == 1, true
	h.mu.Unlock()
	log.Infof("sentry: isolated shared memory backend disk=%v", backend == 1)
	return nil
}

func (h *Host) MemoryBackend() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	if !h.backendKnown {
		return -1
	}
	if h.diskBacked {
		return 1
	}
	return 0
}

func (h *Host) NewMemoryFile(name string) (*pgalloc.MemoryFile, error) {
	if !h.backendKnown {
		return nil, fmt.Errorf("shared memory backend not selected")
	}
	file, err := h.backingFile(name, h.diskBacked)
	if err != nil {
		return nil, err
	}
	memory, err := pgalloc.NewMemoryFile(file, pgalloc.MemoryFileOpts{DiskBackedFile: h.diskBacked})
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	return memory, nil
}

// SwapHost 换入新 host/platform(supervisor 重启后的认养路径);
// 在途 Attach 取会话时快照,新旧会话不混用。
func (h *Host) SwapHost(session proxy.SentryHostProxy, platform proxy.HostPlatformProxy) {
	h.mu.Lock()
	h.session, h.platform = session, platform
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
func (h *Host) Attach(ctx context.Context, config *proxy.ExecutorConfig, memoryFileFD int) (*Attachment, error) {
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
	space, err := h.sessionSnapshot().SpawnAddressSpace(config, int64(memoryFileFD), int64(sockets[1]))
	_ = unix.Close(sockets[1])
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
	client := &control.Client{Cache: h.cache, Resources: h.resources}
	fd := clientFD
	clientFD = -1 // OpenFD 无论成功失败都接管所有权。
	if err := client.OpenFD(fd); err != nil {
		_ = space.Detach()
		_ = client.Close()
		return nil, err
	}
	return &Attachment{ID: space.ID(), proxy: space, control: client, GuestLo: 0, GuestHi: limit, PID: int32(space.PID()), SyscallTID: int32(space.SyscallTID())}, nil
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

func (a *Attachment) DeliverMappingFD(sourceFD uint64, fd int) error {
	return a.control.DeliverMappingFD(context.Background(), sourceFD, fd)
}

func (a *Attachment) Done() <-chan struct{} { return a.control.Done() }
