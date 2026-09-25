//go:build linux || android

package host

import (
	"context"
	"fmt"
	"net/url"
	"os"
	"testing"
	"time"

	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	"github.com/LukeXeon/rosetta/core/pkg/workers/rendezvous"
	"github.com/go-kratos/kratos/v3/middleware/metadata"
	kg "github.com/go-kratos/kratos/v3/transport/grpc"
	"golang.org/x/sys/unix"
)

type probeWorker struct {
	workerpb.UnimplementedWorkerServer
	detached chan struct{}
}

func (*probeWorker) AttachAddressSpace(ctx context.Context, _ *workerpb.AttachAddressSpaceRequest) (*workerpb.AttachAddressSpaceReply, error) {
	fds, err := fdmux.Claim(ctx)
	if err != nil {
		return nil, err
	}
	for _, fd := range fds {
		_ = unix.Close(fd)
	}
	if len(fds) != 4 {
		return nil, fmt.Errorf("worker 会合 FD 数量 %d", len(fds))
	}
	return &workerpb.AttachAddressSpaceReply{GuestLo: 0x100000000, GuestHi: 0x400000000}, nil
}

func (p *probeWorker) DetachAddressSpace(_ context.Context, req *workerpb.DetachAddressSpaceRequest) (*workerpb.Empty, error) {
	if req.GetContainerId() != "container-probe" || len(req.GetNonce()) != 32 {
		return nil, fmt.Errorf("worker 释放身份非法")
	}
	close(p.detached)
	return &workerpb.Empty{}, nil
}

type probeSpawn struct{ workerID string }

func (p probeSpawn) SpawnWorker(ctx context.Context, role, containerID, sentryEndpoint, nonce, rootPath, requestID string) (bool, error) {
	if role != "executor" || containerID != "container-probe" || rootPath != "" || requestID == "" {
		return false, fmt.Errorf("spawn 角色请求非法")
	}
	return false, rendezvous.Announce(ctx, sentryEndpoint, rendezvous.Announcement{
		ContainerID: containerID, WorkerID: p.workerID,
		Endpoint: uds.DirectTarget("rosetta.worker." + p.workerID),
		GuestLo:  0x100000000, GuestHi: 0x400000000,
	}, nonce)
}

func probeFD(t *testing.T) int {
	t.Helper()
	fd, err := unix.MemfdCreate("host-attach-test", unix.MFD_CLOEXEC)
	if err != nil {
		t.Fatal(err)
	}
	if err := unix.Ftruncate(fd, 4096); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = unix.Close(fd) })
	return fd
}

func TestAttachViaSpawnRendezvous(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	workerID := fmt.Sprintf("host-probe-%d", os.Getpid())
	workerName := "rosetta.worker." + workerID
	listener, err := uds.Listen(workerName)
	if err != nil {
		t.Fatal(err)
	}
	rendezvousFDs := fdmux.NewRendezvous()
	side, err := fdmux.ServeSide(workerName, rendezvousFDs)
	if err != nil {
		t.Fatal(err)
	}
	endpoint, _ := url.Parse(uds.DirectTarget(workerName))
	server := kg.NewServer(kg.Listener(listener), kg.Endpoint(endpoint),
		kg.Middleware(metadata.Server(), fdmux.Server(rendezvousFDs)), kg.Timeout(0))
	probe := &probeWorker{detached: make(chan struct{})}
	workerpb.RegisterWorkerServer(server, probe)
	go server.Start(ctx)
	defer func() {
		stop, end := context.WithTimeout(context.Background(), 2*time.Second)
		defer end()
		_ = server.Stop(stop)
		_ = side.Close()
	}()
	host, err := New(fmt.Sprintf("sentry-probe-%d", os.Getpid()), "container-probe", probeSpawn{workerID})
	if err != nil {
		t.Fatal(err)
	}
	go host.Start(ctx)
	defer func() {
		stop, end := context.WithTimeout(context.Background(), 2*time.Second)
		defer end()
		_ = host.Stop(stop)
	}()
	sockets, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer unix.Close(sockets[0])
	defer unix.Close(sockets[1])
	fds := [4]int{probeFD(t), probeFD(t), probeFD(t), sockets[1]}
	attachment, err := host.Attach(ctx, fds[0], fds[1], fds[2], fds[3], 1)
	if err != nil {
		t.Fatal(err)
	}
	if attachment.WorkerID != workerID || attachment.GuestLo != 0x100000000 {
		t.Fatalf("地址空间会合结果错误: %+v", attachment)
	}
	for _, fd := range fds {
		if _, err := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0); err != nil {
			t.Fatalf("原 FD 所有权被错误移交: %v", err)
		}
	}
	if err := attachment.Close(); err != nil {
		t.Fatalf("释放 worker 地址空间: %v", err)
	}
	select {
	case <-probe.detached:
	case <-ctx.Done():
		t.Fatal("worker 未收到释放通知")
	}
	if err := attachment.Close(); err != nil {
		t.Fatalf("重复释放应幂等: %v", err)
	}
}
