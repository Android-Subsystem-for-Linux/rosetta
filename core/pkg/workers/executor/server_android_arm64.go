//go:build android && arm64 && cgo

// Package executor 把宿主启动的 worker 进程接到共享执行面。
package executor

import (
	"context"
	"crypto/subtle"
	"fmt"
	"net/url"
	"sync/atomic"

	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	"github.com/LukeXeon/rosetta/core/internal/a64shim"
	_ "github.com/LukeXeon/rosetta/core/internal/kratosinit"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	"github.com/go-kratos/kratos/v3/middleware/metadata"
	kg "github.com/go-kratos/kratos/v3/transport/grpc"
	"golang.org/x/sys/unix"
)

type Server struct {
	workerpb.UnimplementedWorkerServer
	memberID    string
	containerID string
	nonce       string
	attached    atomic.Bool
	detached    atomic.Bool
	ready       chan struct{}
	done        chan struct{}
}

func (s *Server) DetachAddressSpace(_ context.Context, req *workerpb.DetachAddressSpaceRequest) (*workerpb.Empty, error) {
	if req.GetContainerId() != s.containerID ||
		len(req.GetNonce()) != len(s.nonce) ||
		subtle.ConstantTimeCompare([]byte(req.GetNonce()), []byte(s.nonce)) != 1 {
		return nil, fmt.Errorf("executor: 释放地址空间身份非法")
	}
	if s.detached.CompareAndSwap(false, true) {
		close(s.done)
	}
	return &workerpb.Empty{}, nil
}

func (s *Server) Ping(_ context.Context, req *workerpb.PingRequest) (*workerpb.PingReply, error) {
	if req.GetMemberId() != "" && req.GetMemberId() != s.memberID {
		return nil, fmt.Errorf("executor: worker 身份不匹配")
	}
	return &workerpb.PingReply{MemberId: s.memberID, ContainerId: s.containerID}, nil
}

func (s *Server) AttachAddressSpace(ctx context.Context, req *workerpb.AttachAddressSpaceRequest) (*workerpb.AttachAddressSpaceReply, error) {
	if req.GetContainerId() != s.containerID ||
		len(req.GetNonce()) != len(s.nonce) ||
		subtle.ConstantTimeCompare([]byte(req.GetNonce()), []byte(s.nonce)) != 1 ||
		s.detached.Load() ||
		req.GetNativeThreads() == 0 || req.GetNativeThreads() > 128 {
		return nil, fmt.Errorf("executor: 地址空间会合参数非法")
	}
	if !s.attached.CompareAndSwap(false, true) {
		return nil, fmt.Errorf("executor: 地址空间已经装配")
	}
	if s.detached.Load() {
		s.attached.Store(false)
		return nil, fmt.Errorf("executor: worker 已取消")
	}
	fds, err := fdmux.Claim(ctx)
	if err != nil {
		s.attached.Store(false)
		return nil, err
	}
	if len(fds) != 4 {
		for _, fd := range fds {
			_ = unix.Close(fd)
		}
		s.attached.Store(false)
		return nil, fmt.Errorf("executor: 需要队列、现场、syscall 页和 FD 通道四个描述符")
	}
	defer func() {
		for _, fd := range fds {
			_ = unix.Close(fd)
		}
	}()
	window, err := a64shim.Window()
	if err == nil {
		err = a64shim.StartWorker(fds[0], fds[1], fds[2], fds[3], int(req.GetNativeThreads()))
	}
	if err != nil {
		s.attached.Store(false)
		return nil, err
	}
	if s.ready != nil {
		close(s.ready)
	}
	return &workerpb.AttachAddressSpaceReply{GuestLo: window.Lo, GuestHi: window.Hi}, nil
}

// Runtime 在具体 worker 实例上同时启动 Kratos RPC 和同 UID FD 侧通道。
type Runtime struct {
	grpc  *kg.Server
	side  *fdmux.SideServer
	ready chan struct{}
	done  chan struct{}
}

func NewRuntime(memberID, containerID, nonce string) (*Runtime, error) {
	if memberID == "" || containerID == "" || nonce == "" {
		return nil, fmt.Errorf("executor: 身份参数不完整")
	}
	name := "rosetta.worker." + memberID
	listener, err := uds.Listen(name)
	if err != nil {
		return nil, err
	}
	rendezvous := fdmux.NewRendezvous()
	side, err := fdmux.ServeSide(name, rendezvous)
	if err != nil {
		_ = listener.Close()
		rendezvous.Close()
		return nil, err
	}
	endpoint, err := url.Parse(uds.DirectTarget(name))
	if err != nil {
		_ = side.Close()
		_ = listener.Close()
		return nil, err
	}
	grpcServer := kg.NewServer(
		kg.Listener(listener), kg.Endpoint(endpoint),
		kg.Middleware(metadata.Server(), fdmux.Server(rendezvous)),
		kg.Timeout(0),
	)
	ready := make(chan struct{})
	done := make(chan struct{})
	workerpb.RegisterWorkerServer(grpcServer, &Server{
		memberID: memberID, containerID: containerID, nonce: nonce, ready: ready, done: done,
	})
	return &Runtime{grpc: grpcServer, side: side, ready: ready, done: done}, nil
}

func (r *Runtime) Start(ctx context.Context) error { return r.grpc.Start(ctx) }
func (r *Runtime) Done() <-chan struct{}           { return r.done }

func (r *Runtime) WaitAttached(ctx context.Context) error {
	select {
	case <-r.ready:
		return nil
	case <-r.done:
		return fmt.Errorf("executor: 地址空间在装配前已取消")
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (r *Runtime) Stop(ctx context.Context) error {
	err := r.grpc.Stop(ctx)
	if closeErr := r.side.Close(); err == nil {
		err = closeErr
	}
	return err
}
