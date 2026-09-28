//go:build android && arm64

// Package bind 是唯一的 gomobile 导出面；产品只有一个 libgojni.so。
package bind

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"log"
	"os"
	"strconv"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/control/gateway"
	"github.com/LukeXeon/rosetta/core/pkg/control/registry"
	"github.com/LukeXeon/rosetta/core/pkg/workers/role"
	"github.com/LukeXeon/rosetta/core/pkg/workers/spawn"
)

var nativeHash string

func NewWorkerID() string {
	var bytes [16]byte
	if _, err := rand.Read(bytes[:]); err != nil {
		return ""
	}
	return hex.EncodeToString(bytes[:])
}

type Worker struct {
	dataDir, cacheRoot, workerID, kind, containerID, sentryEndpoint, nonce, rootPath string
}

func NewWorker(dataDir, cacheRoot, workerID, kind, containerID, sentryEndpoint, nonce, rootPath string) (*Worker, error) {
	if dataDir == "" || cacheRoot == "" || workerID == "" || containerID == "" {
		return nil, fmt.Errorf("worker 身份不完整")
	}
	switch kind {
	case "sentry", "executor", "gofer":
	default:
		return nil, fmt.Errorf("worker 角色非法: %q", kind)
	}
	return &Worker{dataDir: dataDir, cacheRoot: cacheRoot, workerID: workerID,
		kind: kind, containerID: containerID, sentryEndpoint: sentryEndpoint,
		nonce: nonce, rootPath: rootPath}, nil
}

func (w *Worker) Serve() error {
	ctx := context.Background()
	switch w.kind {
	case "sentry":
		return role.ServeSentry(ctx, w.dataDir, w.cacheRoot, w.workerID, w.containerID)
	case "executor":
		return role.ServeExecutor(ctx, w.workerID, w.containerID, w.sentryEndpoint, w.nonce)
	case "gofer":
		return role.ServeGofer(ctx, w.workerID, w.containerID, w.sentryEndpoint, w.nonce, w.rootPath, w.dataDir)
	default:
		return fmt.Errorf("worker 角色非法")
	}
}

type Gateway struct {
	dataDir string
	client  *gateway.Client
}

func NewGateway(dataDir string) (*Gateway, error) {
	if dataDir == "" {
		return nil, fmt.Errorf("gateway 缺少应用数据目录")
	}
	return &Gateway{dataDir: dataDir, client: gateway.New(dataDir)}, nil
}

func (g *Gateway) Start() error {
	ctx := context.Background()
	spawner, err := spawn.New(ctx, "gateway")
	if err != nil {
		return err
	}
	defer spawner.Close()
	self := cluster.Member{
		ID:      "gateway-" + strconv.Itoa(os.Getpid()),
		Kind:    registrypb.MemberKind_MEMBER_KIND_GATEWAY,
		HostPID: int32(os.Getpid()),
	}
	runtime, err := registry.NewRuntime(g.dataDir, self, spawner)
	if err != nil {
		return err
	}
	runtime.Server().SetSpawner(spawner)
	defer runtime.Stop(context.Background())
	member := registry.NewMemberClient(g.dataDir, self)
	go func() {
		if err := member.Run(ctx); err != nil {
			log.Printf("gateway 成员注册结束: %v", err)
		}
	}()
	return runtime.Start(ctx)
}

func stdio(stdin, stdout, stderr int64) (*gateway.Stdio, error) {
	return gateway.TakeStdio(int(stdin), int(stdout), int(stderr))
}

func (g *Gateway) Create(id, specJSON string, stdin, stdout, stderr int64) int64 {
	streams, err := stdio(stdin, stdout, stderr)
	if err != nil {
		log.Printf("create stdio: %v", err)
		return -111
	}
	defer streams.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 360*time.Second)
	defer cancel()
	_, err = g.client.Create(ctx, id, specJSON, streams)
	if err != nil {
		log.Printf("create %s: %v", id, err)
		return -111
	}
	return 0
}

func (g *Gateway) StartContainer(id string) int64 {
	ctx, cancel := context.WithTimeout(context.Background(), 120*time.Second)
	defer cancel()
	_, err := g.client.Start(ctx, id)
	if err != nil {
		log.Printf("start %s: %v", id, err)
		return -111
	}
	return 0
}

func (g *Gateway) WaitExit(id string) int64 {
	code, err := g.client.Wait(context.Background(), id)
	if err != nil {
		log.Printf("wait %s: %v", id, err)
		return -111
	}
	return int64(code)
}

func (g *Gateway) State(id string) string {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	state, err := g.client.State(ctx, id)
	if err != nil {
		log.Printf("state %s: %v", id, err)
		return ""
	}
	return state
}

func (g *Gateway) Kill(id string, signo int64, all bool) int64 {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if err := g.client.Signal(ctx, id, int32(signo), all); err != nil {
		log.Printf("kill %s: %v", id, err)
		return -111
	}
	return 0
}

func (g *Gateway) Exec(id, processJSON string, stdin, stdout, stderr int64) int64 {
	streams, err := stdio(stdin, stdout, stderr)
	if err != nil {
		log.Printf("exec stdio: %v", err)
		return -111
	}
	defer streams.Close()
	code, err := g.client.Exec(context.Background(), id, processJSON, streams)
	if err != nil {
		log.Printf("exec %s: %v", id, err)
		return -111
	}
	return int64(code)
}

func (g *Gateway) Pause(id string) int64 {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if err := g.client.Pause(ctx, id); err != nil {
		log.Printf("pause %s: %v", id, err)
		return -111
	}
	return 0
}

func (g *Gateway) Resume(id string) int64 {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if err := g.client.Resume(ctx, id); err != nil {
		log.Printf("resume %s: %v", id, err)
		return -111
	}
	return 0
}

func (g *Gateway) Delete(id string) int64 {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if err := g.client.Delete(ctx, id, true); err != nil {
		log.Printf("delete %s: %v", id, err)
		return -111
	}
	return 0
}

func (g *Gateway) List() string {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	items, err := g.client.List(ctx)
	if err != nil {
		log.Printf("list: %v", err)
		return "[]"
	}
	return items
}
