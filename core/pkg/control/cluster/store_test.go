package cluster

import (
	"context"
	"errors"
	"testing"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
)

func TestMemberGenerationAndTerm(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	leader, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer leader.Close()
	reader, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	term, err := leader.BeginTerm(ctx)
	if err != nil || term != 1 {
		t.Fatalf("首任期: %d, %v", term, err)
	}
	if err := leader.Create(ctx, term, Container{ID: "c1", SpecJSON: "{}"}); err != nil {
		t.Fatal(err)
	}
	member := Member{
		ID: "worker-a", Kind: registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER,
		ContainerID: "c1", HostPID: 101,
		RegistryEndpoint: "passthrough:///registry-a",
		WorkerEndpoint:   "passthrough:///worker-a",
	}
	first, err := leader.Join(ctx, term, member, "created", 0)
	if err != nil || first != 1 {
		t.Fatalf("首 Join: %d, %v", first, err)
	}
	if err := leader.MemberState(ctx, term, member.ID, first, "running", 0); err != nil {
		t.Fatal(err)
	}
	if revision, err := reader.Revision(ctx); err != nil || revision < 4 {
		t.Fatalf("跨句柄修订号: %d, %v", revision, err)
	}
	other := member
	other.ID = "worker-b"
	if _, err := leader.Join(ctx, term, other, "created", 0); !errors.Is(err, ErrRetire) {
		t.Fatalf("重复 worker 应收退: %v", err)
	}
	if err := leader.Create(ctx, term, Container{ID: "c2", SpecJSON: "{}"}); err != nil {
		t.Fatal(err)
	}
	reassigned := member
	reassigned.ContainerID = "c2"
	if _, err := leader.Join(ctx, term, reassigned, "created", 0); !errors.Is(err, ErrRetire) {
		t.Fatalf("成员身份跨容器复用应被拒: %v", err)
	}
	second, err := leader.Join(ctx, term, member, "running", 0)
	if err != nil || second != 2 {
		t.Fatalf("重 Join: %d, %v", second, err)
	}
	if err := leader.MemberDown(ctx, term, member.ID, first, true); err != nil {
		t.Fatal(err)
	}
	got, err := reader.Member(ctx, member.ID)
	if err != nil || got == nil || got.Generation != second {
		t.Fatalf("旧流错误删除新代际: %+v, %v", got, err)
	}
	if err := leader.MemberDown(ctx, term, member.ID, second, true); err != nil {
		t.Fatal(err)
	}
	container, err := reader.Container(ctx, "c1")
	if err != nil || container == nil || container.Status != "stopped" || container.ExitCode != 137 {
		t.Fatalf("死亡终态未持久化: %+v, %v", container, err)
	}
	nextTerm, err := reader.BeginTerm(ctx)
	if err != nil || nextTerm != 2 {
		t.Fatalf("更替任期: %d, %v", nextTerm, err)
	}
	if err := leader.Delete(ctx, term, "c1"); !errors.Is(err, ErrStaleTerm) {
		t.Fatalf("旧任期写入未被挡住: %v", err)
	}
}
