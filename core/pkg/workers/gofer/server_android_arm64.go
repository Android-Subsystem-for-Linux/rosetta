//go:build android && arm64

// Package gofer 服务 OCI rootfs 与 bind 挂载的 gVisor LISAFS 连接。
package gofer

import (
	"context"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"sync"

	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	_ "github.com/LukeXeon/rosetta/core/internal/kratosinit"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/xattr"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	kg "github.com/go-kratos/kratos/v3/transport/grpc"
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

type Server struct {
	workerpb.UnimplementedWorkerServer
	memberID    string
	containerID string
	nonce       string
	rootPath    string
	stateDir    string
	lisa        *lisafs.Server
	ready       chan struct{}
	mu          sync.Mutex
	total       uint32
	attached    map[uint32]struct{}
	sockets     []*unet.Socket
	providers   []*xattr.Provider
	closed      bool
}

func (s *Server) Ping(_ context.Context, req *workerpb.PingRequest) (*workerpb.PingReply, error) {
	if req.GetMemberId() != "" && req.GetMemberId() != s.memberID {
		return nil, fmt.Errorf("gofer: worker 身份不匹配")
	}
	return &workerpb.PingReply{MemberId: s.memberID, ContainerId: s.containerID}, nil
}

func (s *Server) AttachGoferMount(ctx context.Context, req *workerpb.AttachGoferMountRequest) (*workerpb.AttachGoferMountReply, error) {
	if req.GetContainerId() != s.containerID || req.GetNonce() != s.nonce ||
		req.GetTotal() == 0 || req.GetTotal() > 256 || req.GetIndex() >= req.GetTotal() ||
		!filepath.IsAbs(req.GetSourcePath()) ||
		(req.GetIndex() == 0 && req.GetSourcePath() != s.rootPath) {
		return nil, fmt.Errorf("gofer: 挂载会合参数非法")
	}
	fds, err := fdmux.Claim(ctx)
	if err != nil {
		return nil, err
	}
	if len(fds) != 1 {
		for _, fd := range fds {
			_ = unix.Close(fd)
		}
		return nil, fmt.Errorf("gofer: 每个挂载必须交付一个 LISAFS socket")
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed || (s.total != 0 && s.total != req.GetTotal()) {
		_ = unix.Close(fds[0])
		return nil, fmt.Errorf("gofer: 会合已关闭或挂载总数改变")
	}
	if _, exists := s.attached[req.GetIndex()]; exists {
		_ = unix.Close(fds[0])
		return nil, fmt.Errorf("gofer: 挂载序号已使用")
	}
	resolved, err := filepath.EvalSymlinks(req.GetSourcePath())
	if err != nil {
		_ = unix.Close(fds[0])
		return nil, err
	}
	stat, err := os.Stat(resolved)
	if err != nil || (!stat.IsDir() && !stat.Mode().IsRegular()) {
		_ = unix.Close(fds[0])
		return nil, fmt.Errorf("gofer: 源路径不是目录或普通文件: %v", err)
	}
	if req.GetIndex() == 0 && !stat.IsDir() {
		_ = unix.Close(fds[0])
		return nil, fmt.Errorf("gofer: 根文件系统必须是目录")
	}
	providerRoot := resolved
	if !stat.IsDir() {
		providerRoot = filepath.Dir(resolved)
	}
	provider, err := xattr.Open(s.stateDir, providerRoot)
	if err != nil {
		_ = unix.Close(fds[0])
		return nil, err
	}
	socket, err := unet.NewSocket(fds[0])
	if err != nil {
		_ = unix.Close(fds[0])
		_ = provider.Close()
		return nil, err
	}
	config := &fsgofer.Config{
		XattrProvider: provider,
		RUID:          os.Getuid(), EUID: os.Geteuid(), RGID: os.Getgid(), EGID: os.Getegid(),
	}
	connection, err := s.lisa.CreateConnection(socket, resolved,
		fsgofer.ConnectionOpts(req.GetReadonly()), fsgofer.NewConnectionImpl(config))
	if err != nil {
		_ = socket.Close()
		_ = provider.Close()
		return nil, err
	}
	s.lisa.StartConnection(connection)
	s.total = req.GetTotal()
	s.attached[req.GetIndex()] = struct{}{}
	s.sockets = append(s.sockets, socket)
	s.providers = append(s.providers, provider)
	if uint32(len(s.attached)) == s.total {
		close(s.ready)
	}
	return &workerpb.AttachGoferMountReply{IsFile: stat.Mode().IsRegular()}, nil
}

type Runtime struct {
	grpc   *kg.Server
	side   *fdmux.SideServer
	server *Server
	once   sync.Once
}

func NewRuntime(memberID, containerID, nonce, rootPath, stateDir string) (*Runtime, error) {
	if memberID == "" || containerID == "" || nonce == "" || !filepath.IsAbs(rootPath) || stateDir == "" {
		return nil, fmt.Errorf("gofer: 角色参数不完整")
	}
	if err := openProcFD(); err != nil {
		return nil, err
	}
	name := "rosetta.worker." + memberID
	listener, err := uds.Listen(name)
	if err != nil {
		return nil, err
	}
	rendezvousFDs := fdmux.NewRendezvous()
	side, err := fdmux.ServeSide(name, rendezvousFDs)
	if err != nil {
		_ = listener.Close()
		rendezvousFDs.Close()
		return nil, err
	}
	endpoint, err := url.Parse(uds.DirectTarget(name))
	if err != nil {
		_ = side.Close()
		_ = listener.Close()
		return nil, err
	}
	server := &Server{
		memberID: memberID, containerID: containerID, nonce: nonce,
		rootPath: rootPath, stateDir: stateDir, lisa: lisafs.NewServer(),
		ready: make(chan struct{}), attached: make(map[uint32]struct{}),
	}
	grpcServer := kg.NewServer(kg.Listener(listener), kg.Endpoint(endpoint),
		kg.Middleware(fdmux.Server(rendezvousFDs)), kg.Timeout(0))
	workerpb.RegisterWorkerServer(grpcServer, server)
	return &Runtime{grpc: grpcServer, side: side, server: server}, nil
}

func (r *Runtime) Start(ctx context.Context) error { return r.grpc.Start(ctx) }

func (r *Runtime) WaitAttached(ctx context.Context) error {
	select {
	case <-r.server.ready:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (r *Runtime) WaitDisconnected() { r.server.lisa.Wait() }

func (r *Runtime) Stop(ctx context.Context) error {
	var result error
	r.once.Do(func() {
		result = r.grpc.Stop(ctx)
		if err := r.side.Close(); result == nil {
			result = err
		}
		r.server.mu.Lock()
		r.server.closed = true
		for _, socket := range r.server.sockets {
			_ = socket.Close()
		}
		r.server.mu.Unlock()
		r.server.lisa.Wait()
		r.server.lisa.Destroy()
		for _, provider := range r.server.providers {
			_ = provider.Close()
		}
	})
	return result
}
