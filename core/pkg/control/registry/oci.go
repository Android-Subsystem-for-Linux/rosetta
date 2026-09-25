//go:build linux || android

package registry

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"path"
	"regexp"
	"time"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
)

var ociContainerID = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$`)

func validateSpec(id, raw string) error {
	if !ociContainerID.MatchString(id) {
		return fmt.Errorf("registry: OCI 容器 ID 非法")
	}
	var spec specs.Spec
	if err := json.Unmarshal([]byte(raw), &spec); err != nil {
		return fmt.Errorf("registry: OCI config.json 非法: %w", err)
	}
	if spec.Version == "" || spec.Root == nil || spec.Root.Path == "" ||
		spec.Process == nil || !path.IsAbs(spec.Process.Cwd) || len(spec.Process.Args) == 0 {
		return fmt.Errorf("registry: OCI config.json 缺必需字段")
	}
	return nil
}

func requestID() (string, error) {
	var bytes [16]byte
	if _, err := rand.Read(bytes[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(bytes[:]), nil
}

func closeFDs(fds []int) {
	for _, fd := range fds {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
	}
}

func rpcFDs(ctx context.Context, sources []int) (context.Context, func(), error) {
	if len(sources) == 0 {
		return ctx, func() {}, nil
	}
	dups := make([]int, 0, len(sources))
	for _, source := range sources {
		dup, err := unix.Dup(source)
		if err != nil {
			closeFDs(dups)
			return nil, nil, err
		}
		dups = append(dups, dup)
	}
	attached := fdmux.WithFds(ctx, dups...)
	return attached, func() { fdmux.CloseUnsent(attached) }, nil
}

func (s *Server) workerFor(ctx context.Context, id string) (*cluster.Container, *cluster.Member, error) {
	container, err := s.store.Container(ctx, id)
	if err != nil {
		return nil, nil, err
	}
	if container == nil {
		return nil, nil, cluster.ErrNotFound
	}
	if container.WorkerID == "" {
		return container, nil, fmt.Errorf("registry: 容器尚未绑定 sentry worker")
	}
	member, err := s.store.Member(ctx, container.WorkerID)
	if err != nil {
		return nil, nil, err
	}
	if member == nil || member.ContainerID != id || uds.NameOfEndpoint(member.WorkerEndpoint) == "" {
		return container, nil, fmt.Errorf("registry: sentry worker 不在线")
	}
	return container, member, nil
}

func dialWorker(ctx context.Context, member *cluster.Member) (workerpb.WorkerClient, func(), error) {
	name := uds.NameOfEndpoint(member.WorkerEndpoint)
	if name == "" {
		return nil, nil, fmt.Errorf("registry: worker 端点非法")
	}
	conn, err := DialInstance(ctx, name, 0)
	if err != nil {
		return nil, nil, err
	}
	return workerpb.NewWorkerClient(conn), func() { _ = conn.Close() }, nil
}

func (s *Server) waitWorker(ctx context.Context, term uint64, id string) (*cluster.Container, *cluster.Member, error) {
	deadline, cancel := context.WithTimeout(ctx, 45*time.Second)
	defer cancel()
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()
	for {
		container, member, err := s.workerFor(deadline, id)
		if err == nil {
			return container, member, nil
		}
		if errors.Is(err, cluster.ErrNotFound) {
			return nil, nil, err
		}
		if container == nil {
			return nil, nil, err
		}
		if s.leaderTerm() != term {
			return nil, nil, cluster.ErrStaleTerm
		}
		select {
		case <-deadline.Done():
			return nil, nil, fmt.Errorf("registry: 等待 sentry worker 入册: %w", deadline.Err())
		case <-ticker.C:
		}
	}
}

func (s *Server) setStateAfterRPC(ctx context.Context, term uint64, id, expected, next string) error {
	if err := s.store.SetContainerState(ctx, term, id, expected, next, 0); err == nil {
		return nil
	} else {
		container, readErr := s.store.Container(ctx, id)
		if readErr == nil && container != nil && container.Status == next {
			return nil // worker 成员流可能先上报了同一结果。
		}
		return err
	}
}

func (s *Server) CreateContainer(ctx context.Context, req *registrypb.CreateContainerRequest) (*registrypb.CreateContainerReply, error) {
	term, err := s.requireLeader()
	if err != nil {
		return nil, err
	}
	spawner := s.getSpawner()
	if spawner == nil || s.reaper == nil {
		return nil, fmt.Errorf("registry: 本进程未接入 Android spawn 与回收服务")
	}
	if err := validateSpec(req.GetId(), req.GetSpecJson()); err != nil {
		return nil, err
	}
	fds, err := fdmux.Claim(ctx)
	if err != nil {
		return nil, err
	}
	defer closeFDs(fds)
	if len(fds) != 3 {
		return nil, fmt.Errorf("registry: create 须提供三个 stdio FD；缺失路由由 gateway 补 /dev/null")
	}
	if err := s.store.Create(ctx, term, cluster.Container{ID: req.GetId(), SpecJSON: req.GetSpecJson()}); err != nil {
		return nil, err
	}
	rollback := func(cause error, reap bool) (*registrypb.CreateContainerReply, error) {
		if s.leaderTerm() != term {
			return nil, cause // 新任编排者负责接管或回收。
		}
		reapCtx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if reap {
			if _, reapErr := s.reaper.ReapContainer(reapCtx, req.GetId()); reapErr != nil {
				return nil, errors.Join(cause, fmt.Errorf("回收失败: %w", reapErr))
			}
		}
		if deleteErr := s.store.Delete(reapCtx, term, req.GetId()); deleteErr != nil {
			return nil, errors.Join(cause, fmt.Errorf("记录清理失败: %w", deleteErr))
		}
		return nil, cause
	}
	request, err := requestID()
	if err != nil {
		return rollback(err, false)
	}
	exhausted, err := spawner.SpawnSentry(ctx, req.GetId(), request)
	if err != nil {
		// RPC 失败不能证明 Kotlin 没有完成认领；先回收再清账。
		return rollback(err, true)
	}
	if exhausted {
		return rollback(fmt.Errorf("registry: Android worker 名额已满"), false)
	}
	container, member, err := s.waitWorker(ctx, term, req.GetId())
	if err != nil {
		return rollback(err, true)
	}
	client, closeConn, err := dialWorker(ctx, member)
	if err != nil {
		return rollback(err, true)
	}
	defer closeConn()
	stageCtx, release, err := rpcFDs(ctx, fds)
	if err != nil {
		return rollback(err, true)
	}
	defer release()
	if _, err := client.StageContainer(stageCtx, &workerpb.StageContainerRequest{
		Id: container.ID, SpecJson: container.SpecJSON,
	}); err != nil {
		return rollback(err, true)
	}
	if err := s.setStateAfterRPC(ctx, term, container.ID, "creating", "created"); err != nil {
		return nil, err
	}
	return &registrypb.CreateContainerReply{HostPid: member.HostPID}, nil
}

func (s *Server) StartContainer(ctx context.Context, req *registrypb.ContainerRequest) (*registrypb.StartContainerReply, error) {
	term, err := s.requireLeader()
	if err != nil {
		return nil, err
	}
	container, member, err := s.workerFor(ctx, req.GetId())
	if err != nil {
		return nil, err
	}
	if container.Status != "created" {
		return nil, fmt.Errorf("registry: 仅 created 容器可启动")
	}
	client, closeConn, err := dialWorker(ctx, member)
	if err != nil {
		return nil, err
	}
	defer closeConn()
	reply, err := client.StartContainer(ctx, &workerpb.ContainerRequest{Id: req.GetId()})
	if err != nil {
		return nil, err
	}
	if err := s.setStateAfterRPC(ctx, term, req.GetId(), "created", "running"); err != nil {
		return nil, err
	}
	return &registrypb.StartContainerReply{HostPid: reply.GetHostPid()}, nil
}

func (s *Server) SignalContainer(ctx context.Context, req *registrypb.SignalContainerRequest) (*registrypb.Empty, error) {
	if _, err := s.requireLeader(); err != nil {
		return nil, err
	}
	_, member, err := s.workerFor(ctx, req.GetId())
	if err != nil {
		return nil, err
	}
	client, closeConn, err := dialWorker(ctx, member)
	if err != nil {
		return nil, err
	}
	defer closeConn()
	_, err = client.SignalContainer(ctx, &workerpb.SignalContainerRequest{
		Id: req.GetId(), Signo: req.GetSigno(), All: req.GetAll(),
	})
	if err != nil {
		return nil, err
	}
	return &registrypb.Empty{}, nil
}

func (s *Server) ExecContainer(ctx context.Context, req *registrypb.ExecContainerRequest) (*registrypb.WaitContainerReply, error) {
	if _, err := s.requireLeader(); err != nil {
		return nil, err
	}
	var process specs.Process
	if err := json.Unmarshal([]byte(req.GetProcessJson()), &process); err != nil ||
		!path.IsAbs(process.Cwd) || len(process.Args) == 0 {
		return nil, fmt.Errorf("registry: OCI Process JSON 非法")
	}
	_, member, err := s.workerFor(ctx, req.GetId())
	if err != nil {
		return nil, err
	}
	fds, err := fdmux.Claim(ctx)
	if err != nil {
		return nil, err
	}
	defer closeFDs(fds)
	if len(fds) != 3 {
		return nil, fmt.Errorf("registry: exec 须提供三个 stdio FD")
	}
	client, closeConn, err := dialWorker(ctx, member)
	if err != nil {
		return nil, err
	}
	defer closeConn()
	execCtx, release, err := rpcFDs(ctx, fds)
	if err != nil {
		return nil, err
	}
	defer release()
	reply, err := client.ExecContainer(execCtx, &workerpb.ExecContainerRequest{
		Id: req.GetId(), ProcessJson: req.GetProcessJson(),
	})
	if err != nil {
		return nil, err
	}
	return &registrypb.WaitContainerReply{ExitCode: reply.GetExitCode()}, nil
}

func (s *Server) PauseContainer(ctx context.Context, req *registrypb.ContainerRequest) (*registrypb.Empty, error) {
	return s.changeRunningState(ctx, req.GetId(), "running", "paused", true)
}

func (s *Server) ResumeContainer(ctx context.Context, req *registrypb.ContainerRequest) (*registrypb.Empty, error) {
	return s.changeRunningState(ctx, req.GetId(), "paused", "running", false)
}

func (s *Server) changeRunningState(ctx context.Context, id, expected, next string, pause bool) (*registrypb.Empty, error) {
	term, err := s.requireLeader()
	if err != nil {
		return nil, err
	}
	container, member, err := s.workerFor(ctx, id)
	if err != nil {
		return nil, err
	}
	if container.Status != expected {
		return nil, fmt.Errorf("registry: 容器状态 %s 不允许该操作", container.Status)
	}
	client, closeConn, err := dialWorker(ctx, member)
	if err != nil {
		return nil, err
	}
	defer closeConn()
	if pause {
		_, err = client.PauseContainer(ctx, &workerpb.ContainerRequest{Id: id})
	} else {
		_, err = client.ResumeContainer(ctx, &workerpb.ContainerRequest{Id: id})
	}
	if err != nil {
		return nil, err
	}
	if err := s.setStateAfterRPC(ctx, term, id, expected, next); err != nil {
		return nil, err
	}
	return &registrypb.Empty{}, nil
}

func (s *Server) DeleteContainer(ctx context.Context, req *registrypb.DeleteContainerRequest) (*registrypb.Empty, error) {
	term, err := s.requireLeader()
	if err != nil {
		return nil, err
	}
	container, err := s.store.Container(ctx, req.GetId())
	if err != nil {
		return nil, err
	}
	if container == nil {
		return nil, cluster.ErrNotFound
	}
	if !req.GetForce() && container.Status != "stopped" && container.Status != "created" {
		return nil, fmt.Errorf("registry: 运行中的容器需要 force 删除")
	}
	if container.WorkerID != "" {
		if s.reaper == nil {
			return nil, fmt.Errorf("registry: 本进程没有 Android worker 回收服务")
		}
		if _, err := s.reaper.ReapContainer(ctx, req.GetId()); err != nil {
			return nil, err
		}
	}
	if err := s.store.Delete(ctx, term, req.GetId()); err != nil {
		return nil, err
	}
	return &registrypb.Empty{}, nil
}
