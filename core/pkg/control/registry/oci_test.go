//go:build linux || android

package registry

import (
	"context"
	"errors"
	"fmt"
	"net/url"
	"os"
	"testing"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	"github.com/go-kratos/kratos/v3/middleware/metadata"
	kg "github.com/go-kratos/kratos/v3/transport/grpc"
	"golang.org/x/sys/unix"
)

type fakeOCIWorker struct {
	workerpb.UnimplementedWorkerServer
}

func checkStdio(ctx context.Context) error {
	fds, err := fdmux.Claim(ctx)
	if err != nil {
		return err
	}
	defer closeFDs(fds)
	if len(fds) != 3 {
		return fmt.Errorf("worker 收到 %d 个 stdio FD", len(fds))
	}
	for i, fd := range fds {
		var got [1]byte
		if n, err := unix.Pread(fd, got[:], 0); err != nil || n != 1 || got[0] != byte(i+1) {
			return fmt.Errorf("worker 第 %d 个 stdio FD 内容错误", i)
		}
	}
	return nil
}

func (*fakeOCIWorker) StageContainer(ctx context.Context, _ *workerpb.StageContainerRequest) (*workerpb.Empty, error) {
	if err := checkStdio(ctx); err != nil {
		return nil, err
	}
	return &workerpb.Empty{}, nil
}

func (*fakeOCIWorker) StartContainer(context.Context, *workerpb.ContainerRequest) (*workerpb.StartContainerReply, error) {
	return &workerpb.StartContainerReply{HostPid: 4321}, nil
}

func (*fakeOCIWorker) SignalContainer(context.Context, *workerpb.SignalContainerRequest) (*workerpb.Empty, error) {
	return &workerpb.Empty{}, nil
}

func (*fakeOCIWorker) ExecContainer(ctx context.Context, _ *workerpb.ExecContainerRequest) (*workerpb.WaitContainerReply, error) {
	if err := checkStdio(ctx); err != nil {
		return nil, err
	}
	return &workerpb.WaitContainerReply{ExitCode: 42}, nil
}

func (*fakeOCIWorker) PauseContainer(context.Context, *workerpb.ContainerRequest) (*workerpb.Empty, error) {
	return &workerpb.Empty{}, nil
}

func (*fakeOCIWorker) ResumeContainer(context.Context, *workerpb.ContainerRequest) (*workerpb.Empty, error) {
	return &workerpb.Empty{}, nil
}

type fakeOCISpawner struct {
	server *Server
	member cluster.Member
}

type uncertainOCISpawner struct{ fakeOCISpawner }

func (f uncertainOCISpawner) SpawnSentry(ctx context.Context, id, request string) (bool, error) {
	if _, err := f.fakeOCISpawner.SpawnSentry(ctx, id, request); err != nil {
		return false, err
	}
	return false, errors.New("spawn 回答丢失")
}

func (f fakeOCISpawner) SpawnSentry(ctx context.Context, id, _ string) (bool, error) {
	member := f.member
	member.ContainerID = id
	_, err := f.server.store.Join(ctx, f.server.leaderTerm(), member, "creating", 0)
	return false, err
}

type fakeOCIReaper struct{ calls int }

func (r *fakeOCIReaper) ReapContainer(context.Context, string) (int, error) {
	r.calls++
	return 1, nil
}

func markerFD(t *testing.T, marker byte) int {
	t.Helper()
	fd, err := unix.MemfdCreate("rosetta-stdio-test", unix.MFD_CLOEXEC)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := unix.Write(fd, []byte{marker}); err != nil {
		_ = unix.Close(fd)
		t.Fatal(err)
	}
	return fd
}

func stdioContext(t *testing.T, ctx context.Context) context.Context {
	t.Helper()
	return fdmux.WithFds(ctx, markerFD(t, 1), markerFD(t, 2), markerFD(t, 3))
}

func TestOCIForwardingAndFDs(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	dir := t.TempDir()
	name := fmt.Sprintf("rosetta.worker.oci-test-%d", os.Getpid())
	listener, err := uds.Listen(name)
	if err != nil {
		t.Fatal(err)
	}
	rendezvous := fdmux.NewRendezvous()
	side, err := fdmux.ServeSide(name, rendezvous)
	if err != nil {
		t.Fatal(err)
	}
	endpoint, _ := url.Parse(uds.DirectTarget(name))
	workerServer := kg.NewServer(
		kg.Listener(listener), kg.Endpoint(endpoint),
		kg.Middleware(metadata.Server(), fdmux.Server(rendezvous)), kg.Timeout(0))
	workerpb.RegisterWorkerServer(workerServer, &fakeOCIWorker{})
	go workerServer.Start(ctx)
	defer func() {
		stop, end := context.WithTimeout(context.Background(), 2*time.Second)
		defer end()
		_ = workerServer.Stop(stop)
		_ = side.Close()
	}()
	reaper := &fakeOCIReaper{}
	runtime, err := NewRuntime(dir, cluster.Member{ID: "oci-gateway", Kind: registrypb.MemberKind_MEMBER_KIND_GATEWAY}, reaper)
	if err != nil {
		t.Fatal(err)
	}
	runtime.Server().SetSpawner(fakeOCISpawner{server: runtime.Server(), member: cluster.Member{
		ID: "oci-worker", Kind: registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER,
		HostPID: 4321, RegistryEndpoint: uds.DirectTarget("rosetta.registry.oci-worker"),
		WorkerEndpoint: uds.DirectTarget(name),
	}})
	go runtime.Start(ctx)
	defer func() {
		stop, end := context.WithTimeout(context.Background(), 2*time.Second)
		defer end()
		if err := runtime.Stop(stop); err != nil {
			t.Errorf("停止 Registry: %v", err)
		}
	}()
	waitLeader(t, dir, uds.DirectTarget("rosetta.registry.oci-gateway"))
	conn, err := DialInstance(ctx, "rosetta.registry.oci-gateway", 0)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	api := registrypb.NewRegistryClient(conn)
	createCtx := stdioContext(t, ctx)
	create, err := api.CreateContainer(createCtx, &registrypb.CreateContainerRequest{
		Id: "oci-test", SpecJson: `{"ociVersion":"1.0.2","root":{"path":"/tmp"},"process":{"cwd":"/","args":["/bin/true"],"user":{"uid":0,"gid":0}}}`,
	})
	fdmux.CloseUnsent(createCtx)
	if err != nil || create.GetHostPid() != 4321 {
		t.Fatalf("Create 失败: %+v %v", create, err)
	}
	container, err := runtime.Store().Container(ctx, "oci-test")
	if err != nil || container == nil || container.Status != "created" || container.WorkerID != "oci-worker" {
		t.Fatalf("创建后的绑定不正确: %+v %v", container, err)
	}
	if _, err := api.StartContainer(ctx, &registrypb.ContainerRequest{Id: "oci-test"}); err != nil {
		t.Fatal(err)
	}
	if _, err := api.PauseContainer(ctx, &registrypb.ContainerRequest{Id: "oci-test"}); err != nil {
		t.Fatal(err)
	}
	if _, err := api.ResumeContainer(ctx, &registrypb.ContainerRequest{Id: "oci-test"}); err != nil {
		t.Fatal(err)
	}
	if _, err := api.SignalContainer(ctx, &registrypb.SignalContainerRequest{Id: "oci-test", Signo: 15}); err != nil {
		t.Fatal(err)
	}
	execCtx := stdioContext(t, ctx)
	exec, err := api.ExecContainer(execCtx, &registrypb.ExecContainerRequest{
		Id: "oci-test", ProcessJson: `{"cwd":"/","args":["/bin/true"]}`,
	})
	fdmux.CloseUnsent(execCtx)
	if err != nil || exec.GetExitCode() != 42 {
		t.Fatalf("Exec 失败: %+v %v", exec, err)
	}
	if err := runtime.Store().MemberState(ctx, runtime.Server().leaderTerm(), "oci-worker", 1, "stopped", 7); err != nil {
		t.Fatal(err)
	}
	wait, err := api.WaitContainer(ctx, &registrypb.ContainerRequest{Id: "oci-test"})
	if err != nil || wait.GetExitCode() != 7 {
		t.Fatalf("Wait 失败: %+v %v", wait, err)
	}
	if _, err := api.DeleteContainer(ctx, &registrypb.DeleteContainerRequest{Id: "oci-test", Force: true}); err != nil {
		t.Fatal(err)
	}
	if reaper.calls != 1 {
		t.Fatalf("worker 回收次数 %d", reaper.calls)
	}
	runtime.Server().SetSpawner(uncertainOCISpawner{fakeOCISpawner{
		server: runtime.Server(), member: cluster.Member{
			ID: "oci-worker-uncertain", Kind: registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER,
			HostPID: 4322, RegistryEndpoint: uds.DirectTarget("rosetta.registry.oci-worker-uncertain"),
			WorkerEndpoint: uds.DirectTarget(name),
		},
	}})
	uncertainCtx := stdioContext(t, ctx)
	_, err = api.CreateContainer(uncertainCtx, &registrypb.CreateContainerRequest{
		Id: "oci-uncertain", SpecJson: `{"ociVersion":"1.0.2","root":{"path":"/tmp"},"process":{"cwd":"/","args":["/bin/true"],"user":{"uid":0,"gid":0}}}`,
	})
	fdmux.CloseUnsent(uncertainCtx)
	if err == nil || reaper.calls != 2 {
		t.Fatalf("不确定 spawn 结果未回收: err=%v reaps=%d", err, reaper.calls)
	}
	if container, err := runtime.Store().Container(ctx, "oci-uncertain"); err != nil || container != nil {
		t.Fatalf("失败创建记录未清理: %+v %v", container, err)
	}
}
