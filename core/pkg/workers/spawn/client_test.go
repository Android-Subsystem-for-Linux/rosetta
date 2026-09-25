//go:build linux || android

package spawn

import (
	"context"
	"fmt"
	"net"
	"os"
	"testing"
	"time"

	"google.golang.org/grpc"

	spawnpb "github.com/LukeXeon/rosetta/core/api/rosetta/spawn/v1"
)

type companionProbe struct {
	spawnpb.UnimplementedSpawnServer
	received chan string
}

func (s *companionProbe) Spawn(_ context.Context, req *spawnpb.SpawnReq) (*spawnpb.SpawnResp, error) {
	s.received <- req.GetRequestId()
	return &spawnpb.SpawnResp{}, nil
}

func (s *companionProbe) ReapContainer(_ context.Context, _ *spawnpb.ReapReq) (*spawnpb.ReapResp, error) {
	return &spawnpb.ReapResp{Reaped: 2}, nil
}

func TestCompanionRoundTrip(t *testing.T) {
	id := "test-" + fmt.Sprint(os.Getpid())
	lis, err := net.Listen("unix", "@rosetta.spawn."+id)
	if err != nil {
		t.Fatal(err)
	}
	defer lis.Close()
	server := grpc.NewServer()
	probe := &companionProbe{received: make(chan string, 1)}
	spawnpb.RegisterSpawnServer(server, probe)
	go server.Serve(lis)
	defer server.Stop()

	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	client, err := New(ctx, id)
	if err != nil {
		t.Fatal(err)
	}
	defer client.Close()
	exhausted, err := client.SpawnSentry(ctx, "container", "request")
	if err != nil || exhausted {
		t.Fatalf("SpawnSentry: exhausted=%v err=%v", exhausted, err)
	}
	if got := <-probe.received; got != "request" {
		t.Fatalf("request ID = %q", got)
	}
	if n, err := client.ReapContainer(ctx, "container"); err != nil || n != 2 {
		t.Fatalf("ReapContainer: n=%d err=%v", n, err)
	}
}
