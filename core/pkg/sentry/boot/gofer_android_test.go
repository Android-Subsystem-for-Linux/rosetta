//go:build android && arm64

package boot

import (
	"context"
	"fmt"
	"os"
	"testing"
	"time"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/systemruntime"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	"github.com/LukeXeon/rosetta/core/pkg/workers/gofer"
	workerhost "github.com/LukeXeon/rosetta/core/pkg/workers/host"
	"github.com/LukeXeon/rosetta/core/pkg/workers/rendezvous"
)

type probeGoferSpawner struct {
	workerID string
	stateDir string
	runtime  *gofer.Runtime
}

func (p *probeGoferSpawner) SpawnWorker(ctx context.Context, role, containerID, sentryEndpoint,
	nonce, rootPath, requestID string) (bool, error) {
	if role != "gofer" || containerID != "boot-c" || rootPath == "" || requestID == "" {
		return false, fmt.Errorf("gofer spawn 参数非法")
	}
	var err error
	p.runtime, err = gofer.NewRuntime(p.workerID, containerID, nonce, rootPath, p.stateDir)
	if err != nil {
		return false, err
	}
	go p.runtime.Start(ctx)
	return false, rendezvous.Announce(ctx, sentryEndpoint, rendezvous.Announcement{
		ContainerID: containerID, WorkerID: p.workerID,
		Endpoint: uds.DirectTarget("rosetta.worker." + p.workerID),
		GuestLo:  0x100000000, GuestHi: 0x400000000,
	}, nonce)
}

func TestStageGoferThroughKratosFD(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 12*time.Second)
	defer cancel()
	root := t.TempDir()
	filePath := root + "/hello"
	if err := os.WriteFile(filePath, []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	memberID := fmt.Sprintf("boot-gofer-%d", os.Getpid())
	spawner := &probeGoferSpawner{workerID: memberID, stateDir: t.TempDir()}
	defer func() {
		if spawner.runtime == nil {
			return
		}
		stop, end := context.WithTimeout(context.Background(), 2*time.Second)
		defer end()
		if err := spawner.runtime.Stop(stop); err != nil {
			t.Errorf("停止 gofer: %v", err)
		}
	}()
	sentryHost, err := workerhost.New(fmt.Sprintf("boot-sentry-%d", os.Getpid()), "boot-c",
		spawner)
	if err != nil {
		t.Fatal(err)
	}
	go sentryHost.Start(ctx)
	defer func() {
		stop, end := context.WithTimeout(context.Background(), 2*time.Second)
		defer end()
		_ = sentryHost.Stop(stop)
	}()
	attachment, err := sentryHost.AttachGofer(ctx, []workerhost.GoferSource{
		{Path: root}, {Path: filePath},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer attachment.Close()
	if len(attachment.Mounts) != 2 || attachment.Mounts[0].IsFile || !attachment.Mounts[1].IsFile {
		t.Fatalf("gofer 挂载类型错误: %+v", attachment.Mounts)
	}
	if err := spawner.runtime.WaitAttached(ctx); err != nil {
		t.Fatal(err)
	}
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/", Args: []string{"/hello"}},
		Root:    &specs.Root{Path: root},
		Mounts:  []specs.Mount{{Type: "bind", Source: filePath, Destination: "/bound-hello"}},
	}
	runtime, err := New(bootProbePlatform{}, spec, 1)
	if err != nil {
		t.Fatal(err)
	}
	defer runtime.Close()
	var stdio [3]int
	for i := range stdio {
		stdio[i], err = unix.Open("/dev/null", unix.O_RDWR|unix.O_CLOEXEC, 0)
		if err != nil {
			t.Fatal(err)
		}
		defer unix.Close(stdio[i])
	}
	mounts := []GoferMount{
		{FD: attachment.Mounts[0].FD, IsFile: false},
		{FD: attachment.Mounts[1].FD, IsFile: true},
	}
	if err := runtime.Stage("boot-c", mounts, stdio); err != nil {
		t.Fatal(err)
	}
	kctx := runtime.Kernel.SupervisorContext()
	rootDentry := runtime.rootMount.Root(kctx)
	defer rootDentry.DecRef(kctx)
	for _, path := range []string{"/hello", "/bound-hello"} {
		file, err := runtime.Kernel.VFS().OpenAt(kctx, runtime.SetupCreds,
			&vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse(path)},
			&vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatalf("打开 %s: %v", path, err)
		}
		var content [7]byte
		n, err := file.PRead(kctx, usermem.BytesIOSequence(content[:]), 0, vfs.ReadOptions{})
		file.DecRef(kctx)
		if err != nil || n != 7 || string(content[:]) != "rosetta" {
			t.Fatalf("读取 %s: %q %d %v", path, content, n, err)
		}
	}
	xattrPath := &vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse("/bound-hello")}
	if err := runtime.Kernel.VFS().SetXattrAt(kctx, runtime.SetupCreds, xattrPath,
		&vfs.SetXattrOptions{Name: "user.rosetta", Value: "through-gofer"}); err != nil {
		t.Fatalf("树外 xattr 写入失败: %v", err)
	}
	value, err := runtime.Kernel.VFS().GetXattrAt(kctx, runtime.SetupCreds, xattrPath,
		&vfs.GetXattrOptions{Name: "user.rosetta", Size: 128})
	if err != nil || value != "through-gofer" {
		t.Fatalf("树外 xattr 读回失败: %q %v", value, err)
	}
	guestOnly := &vfs.PathOperation{Root: rootDentry, Start: rootDentry,
		Path: fspath.Parse("/overlay-only")}
	created, err := runtime.Kernel.VFS().OpenAt(kctx, runtime.SetupCreds, guestOnly,
		&vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_EXCL | linux.O_WRONLY, Mode: 0o644})
	if err != nil {
		t.Fatal(err)
	}
	_, err = created.Write(kctx, usermem.BytesIOSequence([]byte("guest")), vfs.WriteOptions{})
	created.DecRef(kctx)
	if err != nil {
		t.Fatal(err)
	}
	box64 := &vfs.PathOperation{Root: rootDentry, Start: rootDentry,
		Path: fspath.Parse(systemruntime.Box64Path)}
	if stat, err := runtime.Kernel.VFS().StatAt(kctx, runtime.SetupCreds, box64,
		&vfs.StatOptions{Mask: linux.STATX_TYPE | linux.STATX_SIZE}); err != nil || stat.Size == 0 {
		t.Fatalf("内嵌 Box64 未在 guest 可见: %+v, %v", stat, err)
	}
	for _, hostPath := range []string{root + "/overlay-only", root + systemruntime.Box64Path} {
		if _, err := os.Stat(hostPath); !os.IsNotExist(err) {
			t.Fatalf("guest 内存文件写入了宿主 rootfs %q: %v", hostPath, err)
		}
	}
}
