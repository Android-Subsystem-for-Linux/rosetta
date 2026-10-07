//go:build android && arm64

// Package gofer 服务 OCI rootfs 与 bind 挂载的 gVisor LISAFS 连接。
// 角色对象由 Kotlin 的 IGofer.Stub 经 gomobile 驱动:attachMounts 一次性
// 交付全部挂载源,返回每挂载一条 socketpair 端点(fd 所有权随行)。
package gofer

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sync"

	"github.com/LukeXeon/rosetta/core/pkg/androidapi"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/xattr"
	"golang.org/x/sys/unix"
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

type Worker struct {
	containerID string
	dbFile      string
	lisa        *lisafs.Server

	mu        sync.Mutex
	hasConns  *sync.Cond
	closed    bool
	sockets   []*unet.Socket
	providers []*xattr.Provider
	done      chan struct{}
	doneOnce  sync.Once
}

// Boot 拉起 gofer worker(首个 attachMounts 前完成)。
// dbFile 是共享 SQLite 库(<dataDir>/databases/rosetta.db)。
func Boot(containerID, dbFile string) (*Worker, error) {
	if containerID == "" || !filepath.IsAbs(dbFile) {
		return nil, fmt.Errorf("gofer: 角色参数不完整")
	}
	if err := openProcFD(); err != nil {
		return nil, err
	}
	w := &Worker{
		containerID: containerID, dbFile: dbFile,
		lisa: lisafs.NewServer(), done: make(chan struct{}),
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
		w.doneOnce.Do(func() { close(w.done) })
	}()
	return w, nil
}

type mountSpec struct {
	Path     string `json:"path"`
	ReadOnly bool   `json:"readOnly"`
}

// AttachMounts 一次性交付全部挂载源;返回 [{fd,isFile}] JSON。
// fd 为 LISAFS socketpair 的 gofer 对端,所有权随行移交。
func (w *Worker) AttachMounts(sourcesJSON string) (string, error) {
	var specs []mountSpec
	if err := json.Unmarshal([]byte(sourcesJSON), &specs); err != nil {
		return "", fmt.Errorf("gofer: 挂载源回包: %w", err)
	}
	if len(specs) == 0 || len(specs) > 256 {
		return "", fmt.Errorf("gofer: 挂载源数量非法")
	}
	type result struct {
		FD     int  `json:"fd"`
		IsFile bool `json:"isFile"`
	}
	results := make([]result, 0, len(specs))
	fds := make([]int, 0, len(specs))
	rollback := func(err error) (string, error) {
		for _, fd := range fds {
			_ = unix.Close(fd)
		}
		return "", err
	}
	for index, spec := range specs {
		fd, isFile, err := w.attachMount(index, len(specs), spec)
		if err != nil {
			return rollback(err)
		}
		fds = append(fds, fd)
		results = append(results, result{FD: fd, IsFile: isFile})
	}
	out, err := json.Marshal(results)
	if err != nil {
		return rollback(err)
	}
	return string(out), nil
}

func (w *Worker) attachMount(index, total int, spec mountSpec) (int, bool, error) {
	if !filepath.IsAbs(spec.Path) {
		return -1, false, fmt.Errorf("gofer: 挂载源路径须为绝对路径")
	}
	w.mu.Lock()
	if w.closed {
		w.mu.Unlock()
		return -1, false, fmt.Errorf("gofer: worker 已关闭")
	}
	w.mu.Unlock()
	resolved, err := filepath.EvalSymlinks(spec.Path)
	if err != nil {
		return -1, false, err
	}
	stat, err := os.Stat(resolved)
	if err != nil || (!stat.IsDir() && !stat.Mode().IsRegular()) {
		return -1, false, fmt.Errorf("gofer: 源路径不是目录或普通文件: %v", err)
	}
	if index == 0 && !stat.IsDir() {
		return -1, false, fmt.Errorf("gofer: 根文件系统必须是目录")
	}
	providerRoot := resolved
	if !stat.IsDir() {
		providerRoot = filepath.Dir(resolved)
	}
	provider, err := xattr.Open(w.dbFile, providerRoot)
	if err != nil {
		return -1, false, err
	}
	pair, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		_ = provider.Close()
		return -1, false, err
	}
	serverEnd, clientEnd := pair[0], pair[1]
	socket, err := unet.NewSocket(serverEnd)
	if err != nil {
		_ = unix.Close(serverEnd)
		_ = unix.Close(clientEnd)
		_ = provider.Close()
		return -1, false, err
	}
	config := &fsgofer.Config{
		XattrProvider: provider,
		RUID:          os.Getuid(), EUID: os.Geteuid(), RGID: os.Getgid(), EGID: os.Getegid(),
	}
	if !androidapi.StatxAllowed() {
		config.HostStat = w.hostStat
	}
	connection, err := w.lisa.CreateConnection(socket, resolved,
		fsgofer.ConnectionOpts(spec.ReadOnly), fsgofer.NewConnectionImpl(config))
	if err != nil {
		_ = socket.Close()
		_ = unix.Close(clientEnd)
		_ = provider.Close()
		return -1, false, err
	}
	w.lisa.StartConnection(connection)
	w.mu.Lock()
	w.sockets = append(w.sockets, socket)
	w.providers = append(w.providers, provider)
	w.hasConns.Broadcast()
	w.mu.Unlock()
	return clientEnd, stat.Mode().IsRegular(), nil
}

// hostStat uses the old host ABI without probing a syscall blocked by Android.
// Birth time and newer statx-only fields are absent from the valid-field mask.
func (w *Worker) hostStat(hostFD int) (lisafs.Statx, error) {
	var st unix.Stat_t
	if err := unix.Fstat(hostFD, &st); err != nil {
		return lisafs.Statx{}, err
	}
	return lisafs.Statx{
		Mask: unix.STATX_BASIC_STATS,
		Mode: uint16(st.Mode), Nlink: uint32(st.Nlink), UID: st.Uid, GID: st.Gid,
		Ino: st.Ino, Size: uint64(st.Size), Blocks: uint64(st.Blocks), Blksize: uint32(st.Blksize),
		DevMajor: unix.Major(uint64(st.Dev)), DevMinor: unix.Minor(uint64(st.Dev)),
		RdevMajor: unix.Major(uint64(st.Rdev)), RdevMinor: unix.Minor(uint64(st.Rdev)),
		Atime: lisafs.StatxTimestamp{Sec: st.Atim.Sec, Nsec: uint32(st.Atim.Nsec)},
		Mtime: lisafs.StatxTimestamp{Sec: st.Mtim.Sec, Nsec: uint32(st.Mtim.Nsec)},
		Ctime: lisafs.StatxTimestamp{Sec: st.Ctim.Sec, Nsec: uint32(st.Ctim.Nsec)},
	}, nil
}

// Stop 关停全部连接与 provider。
func (w *Worker) Stop() {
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
	for _, provider := range w.providers {
		_ = provider.Close()
	}
	w.doneOnce.Do(func() { close(w.done) })
}

// WaitDone 阻塞至全部 LISAFS 连接断开或 Stop(gomobile 同步调用)。
func (w *Worker) WaitDone() {
	<-w.done
}
