//go:build android && arm64

// Package sentry 在 Worker PID 内装配容器唯一的 gVisor 内核。
package sentry

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"sync"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/control/registry"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/boot"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/systemruntime"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	workerhost "github.com/LukeXeon/rosetta/core/pkg/workers/host"
	"github.com/LukeXeon/rosetta/core/pkg/workers/spawn"
	"github.com/go-kratos/kratos/v3/middleware/metadata"
	kg "github.com/go-kratos/kratos/v3/transport/grpc"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

type Server struct {
	workerpb.UnimplementedWorkerServer
	workerID, containerID string
	cacheRoot             string
	host                  *workerhost.Host
	platform              *systrap.Systrap
	member                *registry.MemberClient
	mu                    sync.Mutex
	runtime               *boot.Runtime
	status                string
	exitCode              int32
	done                  chan struct{}
	doneOnce              sync.Once
}

func (s *Server) checkID(id string) error {
	if id == "" || id != s.containerID {
		return fmt.Errorf("sentry: 容器身份不匹配")
	}
	return nil
}

func (s *Server) Ping(_ context.Context, req *workerpb.PingRequest) (*workerpb.PingReply, error) {
	if req.GetMemberId() != "" && req.GetMemberId() != s.workerID {
		return nil, fmt.Errorf("sentry: worker 身份不匹配")
	}
	s.mu.Lock()
	status, code := s.status, s.exitCode
	s.mu.Unlock()
	return &workerpb.PingReply{
		MemberId: s.workerID, ContainerId: s.containerID,
		OciState: status, ExitCode: code,
	}, nil
}

func closeFDs(fds []int) {
	for _, fd := range fds {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
	}
}

func sources(spec *specs.Spec) ([]workerhost.GoferSource, error) {
	if spec == nil || spec.Root == nil || !filepath.IsAbs(spec.Root.Path) {
		return nil, fmt.Errorf("sentry: OCI 根路径须为绝对路径")
	}
	result := []workerhost.GoferSource{{Path: spec.Root.Path, ReadOnly: spec.Root.Readonly}}
	for _, mount := range spec.Mounts {
		if mount.Type != "bind" {
			continue
		}
		if !filepath.IsAbs(mount.Source) {
			return nil, fmt.Errorf("sentry: bind 源路径须为绝对路径")
		}
		readOnly := false
		for _, option := range mount.Options {
			switch option {
			case "ro":
				readOnly = true
			case "rw":
				readOnly = false
			}
		}
		result = append(result, workerhost.GoferSource{Path: mount.Source, ReadOnly: readOnly})
	}
	return result, nil
}

func cacheDirectory(root, guestRoot string) (string, error) {
	if !filepath.IsAbs(root) || !filepath.IsAbs(guestRoot) {
		return "", fmt.Errorf("sentry: 系统缓存根须为绝对路径")
	}
	revision, err := systemruntime.ReadFile("REVISION")
	if err != nil {
		return "", err
	}
	hash := sha256.Sum256([]byte(string(revision) + "\x00" + guestRoot))
	directory := filepath.Join(root, "x64loader", hex.EncodeToString(hash[:16]))
	if err := os.MkdirAll(directory, 0o1777); err != nil {
		return "", err
	}
	if err := os.Chmod(directory, 0o1777); err != nil {
		return "", err
	}
	return directory, nil
}

func (s *Server) StageContainer(ctx context.Context, req *workerpb.StageContainerRequest) (*workerpb.Empty, error) {
	if err := s.checkID(req.GetId()); err != nil {
		return nil, err
	}
	var spec specs.Spec
	if err := json.Unmarshal([]byte(req.GetSpecJson()), &spec); err != nil {
		return nil, fmt.Errorf("sentry: OCI spec: %w", err)
	}
	sources, err := sources(&spec)
	if err != nil {
		return nil, err
	}
	cache, err := cacheDirectory(s.cacheRoot, spec.Root.Path)
	if err != nil {
		return nil, err
	}
	sources = append(sources, workerhost.GoferSource{Path: cache})
	s.mu.Lock()
	if s.runtime != nil {
		s.mu.Unlock()
		return nil, fmt.Errorf("sentry: 容器已 Stage")
	}
	s.mu.Unlock()
	fds, err := fdmux.Claim(ctx)
	if err != nil {
		return nil, err
	}
	defer closeFDs(fds)
	if len(fds) != 3 {
		return nil, fmt.Errorf("sentry: Stage 须交付三路 stdio")
	}
	gofer, err := s.host.AttachGofer(ctx, sources)
	if err != nil {
		return nil, err
	}
	defer gofer.Close()
	runtime, err := boot.New(s.platform, &spec, 0)
	if err != nil {
		return nil, err
	}
	mounts := make([]boot.GoferMount, 0, len(gofer.Mounts))
	if len(gofer.Mounts) != len(sources) {
		runtime.Close()
		return nil, fmt.Errorf("sentry: gofer 挂载数量改变")
	}
	for index, mount := range gofer.Mounts {
		item := boot.GoferMount{FD: mount.FD, IsFile: mount.IsFile}
		if index == len(gofer.Mounts)-1 {
			item.InternalDestination = systemruntime.CachePath
		}
		mounts = append(mounts, item)
	}
	if err := runtime.Stage(req.GetId(), mounts, [3]int{fds[0], fds[1], fds[2]}); err != nil {
		runtime.Close()
		return nil, err
	}
	s.mu.Lock()
	if s.runtime != nil {
		s.mu.Unlock()
		runtime.Close()
		return nil, fmt.Errorf("sentry: Stage 竞争")
	}
	s.runtime, s.status = runtime, "created"
	s.mu.Unlock()
	if err := s.member.ReportState("created", 0); err != nil {
		return nil, err
	}
	return &workerpb.Empty{}, nil
}

func (s *Server) current(id string) (*boot.Runtime, error) {
	if err := s.checkID(id); err != nil {
		return nil, err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.runtime == nil {
		return nil, fmt.Errorf("sentry: 容器尚未 Stage")
	}
	return s.runtime, nil
}

func (s *Server) StartContainer(_ context.Context, req *workerpb.ContainerRequest) (*workerpb.StartContainerReply, error) {
	runtime, err := s.current(req.GetId())
	if err != nil {
		return nil, err
	}
	pid, err := runtime.Start()
	if err != nil {
		return nil, err
	}
	s.mu.Lock()
	s.status = "running"
	s.mu.Unlock()
	if err := s.member.ReportState("running", 0); err != nil {
		return nil, err
	}
	go func() {
		code, err := runtime.Wait()
		if err == nil {
			s.mu.Lock()
			s.status, s.exitCode = "stopped", code
			s.mu.Unlock()
			_ = s.member.ReportState("stopped", code)
		}
		leave, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		_ = s.member.Leave(leave)
		cancel()
		s.doneOnce.Do(func() { close(s.done) })
	}()
	return &workerpb.StartContainerReply{HostPid: pid}, nil
}

func (s *Server) WaitContainer(_ context.Context, req *workerpb.ContainerRequest) (*workerpb.WaitContainerReply, error) {
	runtime, err := s.current(req.GetId())
	if err != nil {
		return nil, err
	}
	code, err := runtime.Wait()
	if err != nil {
		return nil, err
	}
	return &workerpb.WaitContainerReply{ExitCode: code}, nil
}

func (s *Server) SignalContainer(_ context.Context, req *workerpb.SignalContainerRequest) (*workerpb.Empty, error) {
	runtime, err := s.current(req.GetId())
	if err != nil {
		return nil, err
	}
	if err := runtime.Signal(req.GetSigno(), req.GetAll()); err != nil {
		return nil, err
	}
	return &workerpb.Empty{}, nil
}

func (s *Server) ExecContainer(ctx context.Context, req *workerpb.ExecContainerRequest) (*workerpb.WaitContainerReply, error) {
	runtime, err := s.current(req.GetId())
	if err != nil {
		return nil, err
	}
	var process specs.Process
	if err := json.Unmarshal([]byte(req.GetProcessJson()), &process); err != nil {
		return nil, err
	}
	fds, err := fdmux.Claim(ctx)
	if err != nil {
		return nil, err
	}
	defer closeFDs(fds)
	if len(fds) != 3 {
		return nil, fmt.Errorf("sentry: Exec 须交付三路 stdio")
	}
	code, err := runtime.Exec(&process, [3]int{fds[0], fds[1], fds[2]})
	if err != nil {
		return nil, err
	}
	return &workerpb.WaitContainerReply{ExitCode: code}, nil
}

func (s *Server) PauseContainer(_ context.Context, req *workerpb.ContainerRequest) (*workerpb.Empty, error) {
	runtime, err := s.current(req.GetId())
	if err != nil {
		return nil, err
	}
	if err := runtime.Pause(); err != nil {
		return nil, err
	}
	s.mu.Lock()
	s.status = "paused"
	s.mu.Unlock()
	if err := s.member.ReportState("paused", 0); err != nil {
		return nil, err
	}
	return &workerpb.Empty{}, nil
}

func (s *Server) ResumeContainer(_ context.Context, req *workerpb.ContainerRequest) (*workerpb.Empty, error) {
	runtime, err := s.current(req.GetId())
	if err != nil {
		return nil, err
	}
	if err := runtime.Resume(); err != nil {
		return nil, err
	}
	s.mu.Lock()
	s.status = "running"
	s.mu.Unlock()
	if err := s.member.ReportState("running", 0); err != nil {
		return nil, err
	}
	return &workerpb.Empty{}, nil
}

type Runtime struct {
	server *Server
	grpc   *kg.Server
	side   *fdmux.SideServer
	once   sync.Once
}

func NewRuntime(workerID, containerID, cacheRoot string, host *workerhost.Host, plat *systrap.Systrap,
	member *registry.MemberClient) (*Runtime, error) {
	if workerID == "" || containerID == "" || !filepath.IsAbs(cacheRoot) || host == nil || plat == nil || member == nil {
		return nil, fmt.Errorf("sentry: 角色参数缺失")
	}
	name := "rosetta.worker." + workerID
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
	grpcServer := kg.NewServer(kg.Listener(listener), kg.Endpoint(endpoint),
		kg.Middleware(metadata.Server(), fdmux.Server(rendezvous)), kg.Timeout(0))
	server := &Server{workerID: workerID, containerID: containerID, cacheRoot: cacheRoot,
		host: host, platform: plat, member: member, status: "creating", done: make(chan struct{})}
	workerpb.RegisterWorkerServer(grpcServer, server)
	return &Runtime{server: server, grpc: grpcServer, side: side}, nil
}

func (r *Runtime) Start(ctx context.Context) error { return r.grpc.Start(ctx) }
func (r *Runtime) Done() <-chan struct{}           { return r.server.done }

func (r *Runtime) Stop(ctx context.Context) error {
	var result error
	r.once.Do(func() {
		result = r.grpc.Stop(ctx)
		if err := r.side.Close(); result == nil {
			result = err
		}
		r.server.mu.Lock()
		runtime := r.server.runtime
		r.server.mu.Unlock()
		if runtime != nil {
			runtime.Close()
		}
	})
	return result
}

func Serve(ctx context.Context, dataDir, cacheRoot, workerID, containerID string) error {
	if dataDir == "" || !filepath.IsAbs(cacheRoot) || workerID == "" || containerID == "" {
		return fmt.Errorf("sentry: 角色身份不完整")
	}
	spawnClient, err := spawn.New(ctx, workerID)
	if err != nil {
		return err
	}
	defer spawnClient.Close()
	self := cluster.Member{
		ID: workerID, Kind: registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER,
		ContainerID: containerID, HostPID: int32(os.Getpid()),
		WorkerEndpoint: uds.DirectTarget("rosetta.worker." + workerID),
	}
	registryRuntime, err := registry.NewRuntime(dataDir, self, spawnClient)
	if err != nil {
		return err
	}
	registryRuntime.Server().SetSpawner(spawnClient)
	defer func() {
		stop, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		_ = registryRuntime.Stop(stop)
	}()
	host, err := workerhost.New(workerID, containerID, spawnClient)
	if err != nil {
		return err
	}
	defer func() {
		stop, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		_ = host.Stop(stop)
	}()
	go registryRuntime.Start(ctx)
	go host.Start(ctx)
	// 向客体暴露宿主 HWCAP(白名单见 cpuid.AllowedHWCap1/2);cpuid 的
	// auxv/cpuinfo 初始化已移植到 android。此前以"20 倍回退源"为由
	// 移除本调用,后查明该归因系误判(此处初始化当时是空操作)。
	cpuid.Initialize()
	limit, err := host.PrepareInitial(ctx)
	if err != nil {
		return err
	}
	platformImpl, err := systrap.NewWorker(platform.Options{DisableFastPath: true,
		DisableSyscallPatching: true}, host, workerhost.NativeThreadPoolSize(), hostarch.Addr(limit))
	if err != nil {
		return err
	}
	member := registry.NewMemberClient(dataDir, self)
	if err := member.ReportState("creating", 0); err != nil {
		return err
	}
	runtime, err := NewRuntime(workerID, containerID, cacheRoot, host, platformImpl, member)
	if err != nil {
		return err
	}
	defer func() {
		stop, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		_ = runtime.Stop(stop)
	}()
	go runtime.Start(ctx)
	memberDone := make(chan error, 1)
	go func() { memberDone <- member.Run(ctx) }()
	select {
	case <-runtime.Done():
		return nil
	case err := <-memberDone:
		return err
	case <-ctx.Done():
		return ctx.Err()
	}
}
