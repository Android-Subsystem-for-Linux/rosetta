//go:build android && arm64

// Package gofer 服务 OCI rootfs 与 bind 挂载的 gVisor LISAFS 连接。
// 角色对象由 Kotlin 的 IGofer.Stub 经 gomobile 驱动:attachMounts 一次性
// 交付全部挂载源,返回每挂载一条 socketpair 端点(fd 所有权随行)。
package gofer

import (
	"fmt"
	"os"
	"path/filepath"
	"sync"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/hostfs"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/lisafs"
	"gvisor.dev/gvisor/pkg/unet"
	"gvisor.dev/gvisor/runsc/fsgofer"
)

var procFD struct {
	once sync.Once
	err  error
}

func openProcFD() error {
	procFD.once.Do(func() { procFD.err = fsgofer.OpenProcSelfFD("/proc/self/fd") })
	return procFD.err
}

type Gofer struct {
	lisa   *lisafs.Server
	hostFS *hostfs.Filesystem

	mu       sync.Mutex
	hasConns *sync.Cond
	closed   bool
	sockets  []*unet.Socket
	done     chan struct{}
	doneOnce sync.Once
}

// Boot 拉起 gofer(首个 attachMounts 前完成)。
func Boot(dataDir string) (*Gofer, error) {
	if err := openProcFD(); err != nil {
		return nil, err
	}
	files, err := hostfs.Open(dataDir, assets.New())
	if err != nil {
		return nil, err
	}
	w := &Gofer{
		lisa: lisafs.NewServer(), hostFS: files, done: make(chan struct{}),
	}
	w.hasConns = sync.NewCond(&w.mu)
	go func() {
		/* lisa.Wait 在零连接时立即返回——必须先等首个连接出现,
		 * 再等待全部断开(sentry 消亡),否则自终结合同被空触发。 */
		w.mu.Lock()
		for len(w.sockets) == 0 && !w.closed {
			w.hasConns.Wait()
		}
		w.mu.Unlock()
		w.lisa.Wait()
		_ = w.hostFS.Close()
		w.doneOnce.Do(func() { close(w.done) })
	}()
	return w, nil
}

// AttachMounts 接收 MountBatchRequest,一次性交付全部挂载源。
// 返回 LocalMountDelivery；metadata 直接使用同源 PB 子消息。
// fd 为 LISAFS socketpair 的 gofer 对端,所有权随行移交。
func (w *Gofer) AttachMounts(encoded []byte) ([]byte, error) {
	var request hostedpb.MountBatchRequest
	if err := proto.Unmarshal(encoded, &request); err != nil {
		return nil, fmt.Errorf("gofer: 挂载源请求: %w", err)
	}
	specs := request.Sources
	if len(specs) == 0 || len(specs) > 256 {
		return nil, fmt.Errorf("gofer: 挂载源数量非法")
	}
	metadata := &hostedpb.MountBatchMetadata{Mounts: make([]*hostedpb.MountMetadata, 0, len(specs))}
	delivery := &hostedpb.LocalMountDelivery{
		LocalFd: make([]int32, 0, len(specs)), Metadata: metadata,
	}
	fds := make([]int, 0, len(specs))
	rollback := func(err error) ([]byte, error) {
		for _, fd := range fds {
			_ = unix.Close(fd)
		}
		return nil, err
	}
	for index, spec := range specs {
		fd, isFile, err := w.attachMount(index, len(specs), spec)
		if err != nil {
			return rollback(err)
		}
		fds = append(fds, fd)
		delivery.LocalFd = append(delivery.LocalFd, int32(fd))
		metadata.Mounts = append(metadata.Mounts, &hostedpb.MountMetadata{IsFile: isFile})
	}
	out, err := proto.Marshal(delivery)
	if err != nil {
		return rollback(err)
	}
	return out, nil
}

func (w *Gofer) attachMount(index, total int, spec *hostedpb.MountSource) (int, bool, error) {
	if !filepath.IsAbs(spec.GetPath()) {
		return -1, false, fmt.Errorf("gofer: 挂载源路径须为绝对路径")
	}
	w.mu.Lock()
	if w.closed {
		w.mu.Unlock()
		return -1, false, fmt.Errorf("gofer: gofer 已关闭")
	}
	w.mu.Unlock()
	resolved, err := w.hostFS.ResolveMount(spec.Path)
	if err != nil {
		return -1, false, err
	}
	stat, err := os.Stat(resolved)
	if err != nil {
		return -1, false, fmt.Errorf("gofer: 读取挂载源属性: %w", err)
	}
	config := &fsgofer.Config{
		RUID: os.Getuid(), EUID: os.Geteuid(), RGID: os.Getgid(), EGID: os.Getegid(),
		DonateMountPointFD: true,
	}
	if err := config.HostUDS.Set(spec.HostUds); err != nil {
		return -1, false, err
	}
	if err := config.HostFifo.Set(spec.HostFifo); err != nil {
		return -1, false, err
	}
	mode := stat.Mode()
	if !stat.IsDir() && !mode.IsRegular() &&
		!(mode&os.ModeSocket != 0 && config.HostUDS.AllowOpen()) &&
		!(mode&os.ModeNamedPipe != 0 && config.HostFifo.AllowOpen()) {
		return -1, false, fmt.Errorf("gofer: 不支持或未允许的挂载源类型: %s (%s)", resolved, mode)
	}
	if index == 0 && !stat.IsDir() {
		return -1, false, fmt.Errorf("gofer: 根文件系统必须是目录")
	}
	pair, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return -1, false, err
	}
	serverEnd, clientEnd := pair[0], pair[1]
	socket, err := unet.NewSocket(serverEnd)
	if err != nil {
		_ = unix.Close(serverEnd)
		_ = unix.Close(clientEnd)
		return -1, false, err
	}
	connection, err := w.lisa.CreateConnection(socket, resolved,
		fsgofer.ConnectionOpts(spec.ReadOnly), w.hostFS.Connection(config, spec.ReadOnly))
	if err != nil {
		_ = socket.Close()
		_ = unix.Close(clientEnd)
		return -1, false, err
	}
	w.lisa.StartConnection(connection)
	w.mu.Lock()
	w.sockets = append(w.sockets, socket)
	w.hasConns.Broadcast()
	w.mu.Unlock()
	return clientEnd, !stat.IsDir(), nil
}

// Stop 关停全部文件服务连接。
func (w *Gofer) Stop() {
	w.mu.Lock()
	if w.closed {
		w.mu.Unlock()
		return
	}
	w.closed = true
	w.hasConns.Broadcast()
	for _, socket := range w.sockets {
		_ = socket.Close()
	}
	w.mu.Unlock()
	w.lisa.Wait()
	w.lisa.Destroy()
	_ = w.hostFS.Close()
	w.doneOnce.Do(func() { close(w.done) })
}

// WaitDone 阻塞至全部 LISAFS 连接断开或 Stop(gomobile 同步调用)。
func (w *Gofer) WaitDone() {
	<-w.done
}
