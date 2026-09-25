//go:build linux || android

package registry

import (
	"context"
	"testing"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/anchorfile"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
)

func waitLeader(t *testing.T, dir, endpoint string) uint64 {
	t.Helper()
	deadline := time.Now().Add(8 * time.Second)
	for time.Now().Before(deadline) {
		anchor, err := anchorfile.Read(dir)
		if err == nil && anchor.Endpoint == endpoint {
			return anchor.Term
		}
		time.Sleep(25 * time.Millisecond)
	}
	t.Fatalf("编排者未上任: %s", endpoint)
	return 0
}

func sendJoin(t *testing.T, ctx context.Context, endpoint, id, containerID, state string) (registrypb.Registry_MembershipClient, func()) {
	t.Helper()
	conn, err := DialInstance(ctx, "rosetta.registry."+endpoint, 10*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	stream, err := registrypb.NewRegistryClient(conn).Membership(ctx)
	if err != nil {
		conn.Close()
		t.Fatal(err)
	}
	join := &registrypb.Join{
		MemberId: id, Kind: registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER,
		ContainerId: containerID, HostPid: 123,
		RegistryEndpoint: "passthrough:///" + id + ".registry",
		WorkerEndpoint:   "passthrough:///" + id + ".worker",
		OciState:         state,
	}
	if err := stream.Send(&registrypb.MemberEvent{Event: &registrypb.MemberEvent_Join{Join: join}}); err != nil {
		conn.Close()
		t.Fatal(err)
	}
	first, err := stream.Recv()
	if err != nil || !first.GetAck().GetAccepted() {
		conn.Close()
		t.Fatalf("成员入册失败: %+v, %v", first, err)
	}
	return stream, func() { _ = stream.CloseSend(); _ = conn.Close() }
}

func TestMembershipAndOrchestratorHandoff(t *testing.T) {
	dir := t.TempDir()
	ctx := context.Background()
	gw := func(id string) cluster.Member {
		return cluster.Member{ID: id, Kind: registrypb.MemberKind_MEMBER_KIND_GATEWAY}
	}
	first, err := NewRuntime(dir, gw("gw-a"), nil)
	if err != nil {
		t.Fatal(err)
	}
	firstDone := make(chan error, 1)
	go func() { firstDone <- first.Start(ctx) }()
	term := waitLeader(t, dir, "passthrough:///rosetta.registry.gw-a")
	select {
	case err := <-firstDone:
		t.Fatalf("首节点 gRPC 未服役: %v", err)
	default:
	}
	second, err := NewRuntime(dir, gw("gw-b"), nil)
	if err != nil {
		t.Fatal(err)
	}
	secondDone := make(chan error, 1)
	go func() { secondDone <- second.Start(ctx) }()
	select {
	case err := <-secondDone:
		t.Fatalf("次节点 gRPC 未服役: %v", err)
	default:
	}
	if second.Server().leaderTerm() != 0 {
		t.Fatal("第二个 gateway 不应同时成为编排者")
	}
	if err := first.Store().Create(ctx, term, cluster.Container{ID: "c1", SpecJSON: "{}"}); err != nil {
		t.Fatal(err)
	}
	stream, closeStream := sendJoin(t, ctx, "gw-a", "worker-a", "c1", "created")
	if err := stream.Send(&registrypb.MemberEvent{Event: &registrypb.MemberEvent_State{
		State: &registrypb.MemberState{ContainerId: "c1", OciState: "stopped", ExitCode: 3},
	}}); err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&registrypb.MemberEvent{Event: &registrypb.MemberEvent_Leave{Leave: &registrypb.Leave{}}}); err != nil {
		t.Fatal(err)
	}
	leaveAck, err := stream.Recv()
	if err != nil || leaveAck.GetLeaveAck() == nil {
		t.Fatalf("LeaveAck: %+v, %v", leaveAck, err)
	}
	closeStream()
	container, err := first.Store().Container(ctx, "c1")
	if err != nil || container == nil || container.Status != "stopped" || container.ExitCode != 3 {
		t.Fatalf("终态未持久化: %+v, %v", container, err)
	}
	if err := first.Store().Create(ctx, term, cluster.Container{ID: "c2", SpecJSON: "{}"}); err != nil {
		t.Fatal(err)
	}
	workerListener, err := uds.Listen("worker-b.registry")
	if err != nil {
		t.Fatal(err)
	}
	defer workerListener.Close()
	memberClient := NewMemberClient(dir, cluster.Member{
		ID: "worker-b", Kind: registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER,
		ContainerID: "c2", HostPID: 123,
		RegistryEndpoint: "passthrough:///worker-b.registry",
		WorkerEndpoint:   "passthrough:///worker-b.worker",
	})
	if err := memberClient.ReportState("running", 0); err != nil {
		t.Fatal(err)
	}
	memberCtx, cancelMember := context.WithCancel(ctx)
	memberDone := make(chan error, 1)
	go func() { memberDone <- memberClient.Run(memberCtx) }()
	joinedDeadline := time.Now().Add(5 * time.Second)
	for {
		member, err := first.Store().Member(ctx, "worker-b")
		if err == nil && member != nil && member.JoinedTerm == term {
			break
		}
		if time.Now().After(joinedDeadline) {
			t.Fatalf("成员客户端未入册: %+v, %v", member, err)
		}
		time.Sleep(25 * time.Millisecond)
	}
	stopCtx, cancel := context.WithTimeout(ctx, 2*time.Second)
	if err := first.Stop(stopCtx); err != nil {
		t.Fatal(err)
	}
	cancel()
	nextTerm := waitLeader(t, dir, "passthrough:///rosetta.registry.gw-b")
	if nextTerm <= term {
		t.Fatalf("任期未增长: %d -> %d", term, nextTerm)
	}
	joinedDeadline = time.Now().Add(5 * time.Second)
	for {
		member, err := second.Store().Member(ctx, "worker-b")
		if err == nil && member != nil && member.Generation >= 2 && member.JoinedTerm == nextTerm {
			break
		}
		if time.Now().After(joinedDeadline) {
			t.Fatalf("更替后成员未自动重入册: %+v, %v", member, err)
		}
		time.Sleep(25 * time.Millisecond)
	}
	container, err = second.Store().Container(ctx, "c1")
	if err != nil || container == nil || container.ExitCode != 3 {
		t.Fatalf("退出码未跨任期保存: %+v, %v", container, err)
	}
	cancelMember()
	select {
	case <-memberDone:
	case <-time.After(2 * time.Second):
		t.Fatal("成员客户端取消后未退出")
	}
	stopCtx, cancel = context.WithTimeout(ctx, 2*time.Second)
	defer cancel()
	if err := second.Stop(stopCtx); err != nil {
		t.Fatal(err)
	}
}
