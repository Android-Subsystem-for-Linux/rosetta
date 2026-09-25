//go:build linux || android

package gateway

import (
	"context"
	"testing"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/anchorfile"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/control/registry"
	"golang.org/x/sys/unix"
)

func leaderAt(t *testing.T, dir, endpoint string) uint64 {
	t.Helper()
	deadline := time.Now().Add(8 * time.Second)
	for time.Now().Before(deadline) {
		anchor, err := anchorfile.Read(dir)
		if err == nil && anchor.Endpoint == endpoint {
			return anchor.Term
		}
		time.Sleep(20 * time.Millisecond)
	}
	t.Fatalf("编排者未发布 %s", endpoint)
	return 0
}

func TestWaitAcrossOrchestratorHandoff(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 12*time.Second)
	defer cancel()
	dir := t.TempDir()
	member := func(id string) cluster.Member {
		return cluster.Member{ID: id, Kind: registrypb.MemberKind_MEMBER_KIND_GATEWAY}
	}
	first, err := registry.NewRuntime(dir, member("gateway-one"), nil)
	if err != nil {
		t.Fatal(err)
	}
	go first.Start(ctx)
	term := leaderAt(t, dir, "passthrough:///rosetta.registry.gateway-one")
	second, err := registry.NewRuntime(dir, member("gateway-two"), nil)
	if err != nil {
		t.Fatal(err)
	}
	go second.Start(ctx)
	defer func() {
		stop, end := context.WithTimeout(context.Background(), 2*time.Second)
		defer end()
		_ = second.Stop(stop)
	}()
	if err := first.Store().Create(ctx, term, cluster.Container{ID: "c1", SpecJSON: "{}"}); err != nil {
		t.Fatal(err)
	}
	client := New(dir)
	state, err := client.State(ctx, "c1")
	if err != nil || state == "" {
		t.Fatalf("gateway 状态发现失败: %q %v", state, err)
	}
	listed, err := client.List(ctx)
	if err != nil || listed == "" {
		t.Fatalf("gateway 列表发现失败: %q %v", listed, err)
	}
	type result struct {
		exit int32
		err  error
	}
	ready := make(chan result, 1)
	go func() {
		exit, err := client.Wait(ctx, "c1")
		ready <- result{exit, err}
	}()
	time.Sleep(100 * time.Millisecond)
	stop, end := context.WithTimeout(ctx, 2*time.Second)
	if err := first.Stop(stop); err != nil {
		t.Fatal(err)
	}
	end()
	nextTerm := leaderAt(t, dir, "passthrough:///rosetta.registry.gateway-two")
	if nextTerm <= term {
		t.Fatal("编排任期没有增长")
	}
	if err := second.Store().SetContainerState(ctx, nextTerm, "c1", "creating", "stopped", 7); err != nil {
		t.Fatal(err)
	}
	select {
	case got := <-ready:
		if got.err != nil || got.exit != 7 {
			t.Fatalf("更替后的 Wait 结果错误: exit=%d err=%v", got.exit, got.err)
		}
	case <-ctx.Done():
		t.Fatal("更替后的 Wait 未返回")
	}
}

func TestTakeStdioClosesDetachedFDs(t *testing.T) {
	fd, err := unix.Open("/dev/null", unix.O_RDWR|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	streams, err := TakeStdio(fd, -1, -1)
	if err != nil {
		t.Fatal(err)
	}
	ownedFDs := streams.fds
	for _, owned := range ownedFDs {
		var stat unix.Stat_t
		if err := unix.Fstat(owned, &stat); err != nil {
			t.Fatal(err)
		}
	}
	streams.Close()
	for _, owned := range ownedFDs {
		if owned >= 0 {
			if _, err := unix.FcntlInt(uintptr(owned), unix.F_GETFD, 0); err != unix.EBADF {
				t.Fatalf("FD %d 未关闭: %v", owned, err)
			}
		}
	}
}
