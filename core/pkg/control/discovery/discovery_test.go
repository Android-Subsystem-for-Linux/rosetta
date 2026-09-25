package discovery

import (
	"context"
	"errors"
	"testing"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
)

func TestCrossHandleWatchAndWorkerLocation(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	dir := t.TempDir()
	leader, err := cluster.Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer leader.Close()
	reader, err := cluster.Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	term, err := leader.BeginTerm(ctx)
	if err != nil {
		t.Fatal(err)
	}
	d := New(reader)
	watch, err := d.Watch(ctx, SvcWorker)
	if err != nil {
		t.Fatal(err)
	}
	defer watch.Stop()
	first, err := watch.Next()
	if err != nil || len(first) != 0 {
		t.Fatalf("初始目录: %v, %v", first, err)
	}
	if err := leader.Create(ctx, term, cluster.Container{ID: "c1", SpecJSON: "{}"}); err != nil {
		t.Fatal(err)
	}
	member := cluster.Member{
		ID: "worker-1", Kind: registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER,
		ContainerID: "c1", HostPID: 313,
		RegistryEndpoint: "passthrough:///registry-1", WorkerEndpoint: "passthrough:///worker-1",
	}
	generation, err := leader.Join(ctx, term, member, "created", 0)
	if err != nil {
		t.Fatal(err)
	}
	seen, err := watch.Next()
	if err != nil || len(seen) != 1 || seen[0].Endpoints[0] != member.WorkerEndpoint {
		t.Fatalf("跨句柄发现失败: %v, %v", seen, err)
	}
	container, err := reader.Container(ctx, "c1")
	if err != nil || container == nil || container.WorkerID != member.ID {
		t.Fatalf("容器定位缺 worker 绑定: %+v, %v", container, err)
	}
	located, err := reader.Member(ctx, container.WorkerID)
	if err != nil || located == nil || located.WorkerEndpoint != member.WorkerEndpoint {
		t.Fatalf("gateway 不能定位 worker: %+v, %v", located, err)
	}
	if err := leader.MemberDown(ctx, term, member.ID, generation, false); err != nil {
		t.Fatal(err)
	}
	removed, err := watch.Next()
	if err != nil || len(removed) != 0 {
		t.Fatalf("成员离开后未收敛: %v, %v", removed, err)
	}
	_ = watch.Stop()
	if _, err := watch.Next(); !errors.Is(err, context.Canceled) {
		t.Fatalf("停止 watcher 后 Next 未结束: %v", err)
	}
}
