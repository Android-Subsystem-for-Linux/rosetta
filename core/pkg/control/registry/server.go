//go:build linux || android

// Package registry 实现成员流、编排者更替和 OCI 控制面入口。
package registry

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"sync"
	"sync/atomic"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/anchorfile"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	krerrors "github.com/go-kratos/kratos/v3/errors"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

type Reaper interface {
	ReapContainer(context.Context, string) (int, error)
}

type Spawner interface {
	SpawnSentry(context.Context, string, string) (bool, error)
}

type Server struct {
	registrypb.UnimplementedRegistryServer
	store     *cluster.Store
	dataDir   string
	self      cluster.Member
	reaper    Reaper
	mu        sync.RWMutex
	spawner   Spawner
	publisher *anchorfile.Publisher
	term      uint64
	closing   atomic.Bool
	stop      chan struct{}
	stopOnce  sync.Once
	wg        sync.WaitGroup
}

func NewServer(store *cluster.Store, dataDir string, self cluster.Member, reaper Reaper) *Server {
	return &Server{store: store, dataDir: dataDir, self: self, reaper: reaper, stop: make(chan struct{})}
}

// SetSpawner 在 Registry 开始接收创建请求前接入本进程的伴生 spawn RPC。
func (s *Server) SetSpawner(spawner Spawner) {
	s.mu.Lock()
	s.spawner = spawner
	s.mu.Unlock()
}

func (s *Server) getSpawner() Spawner {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.spawner
}

func (s *Server) leaderTerm() uint64 {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.term
}

func (s *Server) redirectEndpoint() string {
	anchor, err := anchorfile.Read(s.dataDir)
	if err != nil {
		return ""
	}
	return anchor.Endpoint
}

func (s *Server) requireLeader() (uint64, error) {
	if term := s.leaderTerm(); term != 0 && !s.closing.Load() {
		return term, nil
	}
	return 0, krerrors.New(409, "NOT_ORCHESTRATOR", "请求应发送给现任编排者").
		WithMetadata(map[string]string{"orchestrator": s.redirectEndpoint()})
}

func (s *Server) startElection() {
	s.wg.Add(1)
	go func() {
		defer s.wg.Done()
		campaign := time.NewTicker(500 * time.Millisecond)
		reconcile := time.NewTicker(2 * time.Second)
		defer campaign.Stop()
		defer reconcile.Stop()
		s.tryOrchestrate()
		for {
			select {
			case <-s.stop:
				return
			case <-campaign.C:
				s.tryOrchestrate()
			case <-reconcile.C:
				if term := s.leaderTerm(); term != 0 {
					s.reconcile(term)
				}
			}
		}
	}()
}

func (s *Server) tryOrchestrate() {
	if s.closing.Load() || s.leaderTerm() != 0 {
		return
	}
	publisher, err := anchorfile.Acquire(s.dataDir)
	if errors.Is(err, anchorfile.ErrHeld) {
		return
	}
	if err != nil {
		slog.Warn("编排者竞选失败", "err", err)
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	term, err := s.store.BeginTerm(ctx)
	if err == nil {
		err = publisher.Publish(s.self.RegistryEndpoint, term)
	}
	if err != nil {
		_ = publisher.Close()
		slog.Warn("编排者发布失败", "err", err)
		return
	}
	selfState := ""
	if s.self.Kind == registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER {
		if container, err := s.store.Container(ctx, s.self.ContainerID); err == nil && container != nil {
			selfState = container.Status
		}
	}
	if _, err := s.store.Join(ctx, term, s.self, selfState, 0); err != nil {
		_ = publisher.Close()
		slog.Warn("编排者自注册失败", "err", err)
		return
	}
	s.mu.Lock()
	if s.closing.Load() || s.publisher != nil {
		s.mu.Unlock()
		_ = publisher.Close()
		return
	}
	s.publisher, s.term = publisher, term
	s.mu.Unlock()
	slog.Info("编排者上任", "term", term, "member", s.self.ID)
}

func (s *Server) stopElection() {
	s.closing.Store(true)
	s.stopOnce.Do(func() { close(s.stop) })
	s.wg.Wait()
}

func (s *Server) releaseLeader() {
	s.mu.Lock()
	publisher := s.publisher
	s.publisher = nil
	s.term = 0
	s.mu.Unlock()
	if publisher != nil {
		_ = publisher.Close()
	}
}

func (s *Server) reconcile(term uint64) {
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	members, err := s.store.Members(ctx)
	if err != nil {
		slog.Warn("成员对账读取失败", "err", err)
		return
	}
	for _, member := range members {
		if member.ID == s.self.ID || member.JoinedTerm == term {
			continue
		}
		if reachable(member.RegistryEndpoint) {
			continue
		}
		if err := s.store.MemberDown(ctx, term, member.ID, member.Generation, false); err != nil {
			slog.Warn("成员对账摘册失败", "member", member.ID, "err", err)
			continue
		}
		s.verifiedDeath(ctx, term, member)
	}
}

func reachable(endpoint string) bool {
	name := uds.NameOfEndpoint(endpoint)
	if name == "" {
		return false
	}
	ctx, cancel := context.WithTimeout(context.Background(), 200*time.Millisecond)
	defer cancel()
	conn, err := uds.Dial(ctx, name)
	if err != nil {
		return false
	}
	_ = conn.Close()
	return true
}

func (s *Server) verifiedDeath(ctx context.Context, term uint64, member cluster.Member) {
	if member.Kind != registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER || member.ContainerID == "" {
		return
	}
	if err := s.store.MarkWorkerDead(ctx, term, member.ID, member.ContainerID); err != nil {
		slog.Warn("容器死亡标记失败", "container", member.ContainerID, "err", err)
		return
	}
	if s.reaper != nil {
		go func() {
			ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
			defer cancel()
			if _, err := s.reaper.ReapContainer(ctx, member.ContainerID); err != nil {
				slog.Warn("死亡 worker 回收失败", "container", member.ContainerID, "err", err)
			}
		}()
	}
}

func (s *Server) checkAfterDisconnect(term uint64, member cluster.Member) {
	timer := time.NewTimer(2 * time.Second)
	defer timer.Stop()
	select {
	case <-s.stop:
		return
	case <-timer.C:
	}
	if s.closing.Load() || s.leaderTerm() != term {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	current, err := s.store.Member(ctx, member.ID)
	if err != nil {
		return
	}
	if current != nil {
		if current.Generation != member.Generation {
			return
		} // 新流已重 Join
		if reachable(member.RegistryEndpoint) {
			return
		}
		if err := s.store.MemberDown(ctx, term, member.ID, member.Generation, false); err != nil {
			return
		}
	}
	if reachable(member.RegistryEndpoint) {
		return
	}
	s.verifiedDeath(ctx, term, member)
}

func (s *Server) Membership(stream registrypb.Registry_MembershipServer) error {
	first, err := stream.Recv()
	if err != nil {
		return err
	}
	join := first.GetJoin()
	if join == nil {
		return fmt.Errorf("Membership 首帧必须为 Join")
	}
	term, leaderErr := s.requireLeader()
	if leaderErr != nil {
		return stream.Send(&registrypb.LeaderEvent{Event: &registrypb.LeaderEvent_Ack{
			Ack: &registrypb.JoinAck{Accepted: false, OrchestratorEndpoint: s.redirectEndpoint(), Reason: "not orchestrator"},
		}})
	}
	member := cluster.Member{
		ID: join.GetMemberId(), Kind: join.GetKind(), ContainerID: join.GetContainerId(),
		HostPID: join.GetHostPid(), RegistryEndpoint: join.GetRegistryEndpoint(),
		WorkerEndpoint: join.GetWorkerEndpoint(),
	}
	generation, err := s.store.Join(stream.Context(), term, member, join.GetOciState(), join.GetExitCode())
	if errors.Is(err, cluster.ErrRetire) {
		_ = stream.Send(&registrypb.LeaderEvent{Event: &registrypb.LeaderEvent_Ack{
			Ack: &registrypb.JoinAck{Accepted: false, Reason: "retire", Term: term},
		}})
		_ = stream.Send(&registrypb.LeaderEvent{Event: &registrypb.LeaderEvent_Retire{Retire: &registrypb.Retire{}}})
		return nil
	}
	if err != nil {
		return err
	}
	graceful := false
	defer func() {
		if graceful || s.closing.Load() {
			return
		}
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		if err := s.store.MemberDown(ctx, term, member.ID, generation, false); err != nil {
			slog.Warn("成员流断摘册失败", "member", member.ID, "err", err)
		}
		cancel()
		go s.checkAfterDisconnect(term, member)
	}()
	if err := stream.Send(&registrypb.LeaderEvent{Event: &registrypb.LeaderEvent_Ack{
		Ack: &registrypb.JoinAck{Accepted: true, Term: term},
	}}); err != nil {
		return err
	}
	for {
		event, err := stream.Recv()
		if err != nil {
			if errors.Is(err, io.EOF) {
				return nil
			}
			return err
		}
		switch body := event.GetEvent().(type) {
		case *registrypb.MemberEvent_State:
			if body.State.GetContainerId() != member.ContainerID {
				return fmt.Errorf("Membership 容器身份不匹配")
			}
			if err := s.store.MemberState(stream.Context(), term, member.ID, generation,
				body.State.GetOciState(), body.State.GetExitCode()); err != nil {
				return err
			}
		case *registrypb.MemberEvent_Leave:
			if err := s.store.MemberDown(stream.Context(), term, member.ID, generation, false); err != nil {
				return err
			}
			graceful = true
			return stream.Send(&registrypb.LeaderEvent{Event: &registrypb.LeaderEvent_LeaveAck{
				LeaveAck: &registrypb.LeaveAck{},
			}})
		default:
			return fmt.Errorf("Membership 收到非法帧")
		}
	}
}

func (s *Server) ContainerState(ctx context.Context, req *registrypb.ContainerRequest) (*registrypb.ContainerStateReply, error) {
	if _, err := s.requireLeader(); err != nil {
		return nil, err
	}
	container, err := s.store.Container(ctx, req.GetId())
	if err != nil {
		return nil, err
	}
	if container == nil {
		return nil, cluster.ErrNotFound
	}
	state := struct {
		OCIVersion string `json:"ociVersion"`
		ID         string `json:"id"`
		Status     string `json:"status"`
		PID        int32  `json:"pid"`
		Bundle     string `json:"bundle"`
	}{"1.0.2", container.ID, container.Status, container.HostPID, ""}
	data, err := json.Marshal(state)
	if err != nil {
		return nil, err
	}
	return &registrypb.ContainerStateReply{OciStateJson: string(data)}, nil
}

func (s *Server) ListContainers(ctx context.Context, _ *registrypb.Empty) (*registrypb.ListContainersReply, error) {
	if _, err := s.requireLeader(); err != nil {
		return nil, err
	}
	containers, err := s.store.Containers(ctx)
	if err != nil {
		return nil, err
	}
	result := &registrypb.ListContainersReply{}
	for _, container := range containers {
		result.Containers = append(result.Containers, &registrypb.ContainerInfo{
			Id: container.ID, Status: container.Status,
			HostPid: container.HostPID,
		})
	}
	return result, nil
}

func (s *Server) WaitContainer(ctx context.Context, req *registrypb.ContainerRequest) (*registrypb.WaitContainerReply, error) {
	if _, err := s.requireLeader(); err != nil {
		return nil, err
	}
	ticker := time.NewTicker(200 * time.Millisecond)
	defer ticker.Stop()
	for {
		container, err := s.store.Container(ctx, req.GetId())
		if err != nil {
			return nil, err
		}
		if container == nil {
			return nil, cluster.ErrNotFound
		}
		if container.Status == "stopped" {
			return &registrypb.WaitContainerReply{ExitCode: container.ExitCode}, nil
		}
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-s.stop:
			return nil, status.Error(codes.Unavailable, "registry: 编排者关停")
		case <-ticker.C:
			if s.leaderTerm() == 0 {
				return nil, status.Error(codes.Unavailable, "registry: 编排者更替")
			}
		}
	}
}
