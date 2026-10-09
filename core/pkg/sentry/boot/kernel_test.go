//go:build linux || android

package boot

import (
	"fmt"
	"os"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/lisafs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/unet"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/runsc/fsgofer"
)

type bootProbePlatform struct {
	platform.NoCPUPreemptionDetection
	platform.NoCPUNumbers
}

func (bootProbePlatform) SupportsAddressSpaceIO() bool  { return false }
func (bootProbePlatform) HaveGlobalMemoryBarrier() bool { return false }
func (bootProbePlatform) GlobalMemoryBarrier() error {
	return fmt.Errorf("探针平台无全局屏障")
}
func (bootProbePlatform) MapUnit() uint64               { return 0 }
func (bootProbePlatform) MinUserAddress() hostarch.Addr { return 0x10000 }
func (bootProbePlatform) MaxUserAddress() hostarch.Addr { return 0x4000000000 }
func (bootProbePlatform) NewAddressSpace() (platform.AddressSpace, error) {
	return nil, fmt.Errorf("探针不执行客体代码")
}
func (bootProbePlatform) NewContext(context.Context) platform.Context { return nil }
func (bootProbePlatform) SeccompInfo() platform.SeccompInfo {
	return platform.StaticSeccompInfo{PlatformName: "boot-probe"}
}
func (bootProbePlatform) ConcurrencyCount() int { return 1 }

func TestKernelInitialization(t *testing.T) {
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{
			User: specs.User{UID: 0, GID: 0},
			Cwd:  "/", Args: []string{"/bin/true"},
		},
		Root: &specs.Root{Path: "/tmp"},
	}
	runtime, err := New(bootProbePlatform{}, spec, 1, nil, assets.New(), nil)
	if err != nil {
		t.Fatal(err)
	}
	if runtime.Kernel == nil || runtime.Kernel.MemoryFile() == nil || runtime.Kernel.VFS() == nil ||
		runtime.UserNS.MapFromKUID(runtime.TaskCreds.EffectiveKUID) != 0 {
		t.Fatal("内核、VFS 或虚拟 root 身份未装配")
	}
	runtime.Close()
}

func TestStageGoferRoot(t *testing.T) {
	bootProbePlatform{}.stageGoferRoot(t, false, nil)
}

func TestStageReadonlyGoferRoot(t *testing.T) {
	bootProbePlatform{}.stageGoferRoot(t, true, nil)
}

func TestFailedInitKeepsRuntimeMountReference(t *testing.T) {
	bootProbePlatform{}.stageGoferRoot(t, false, func(runtime *Runtime, _ string) {
		for _, path := range []string{"/missing", "/hello", "/missing"} {
			runtime.Spec.Process.Args = []string{path}
			if _, err := runtime.Start(); err == nil {
				t.Fatalf("unexpectedly started %q", path)
			}
			root := runtime.rootMount.Root(runtime.Kernel.SupervisorContext())
			root.DecRef(runtime.Kernel.SupervisorContext())
		}
	})
}

func (p bootProbePlatform) stageGoferRoot(t *testing.T, readonly bool, verify func(*Runtime, string), extraMounts ...specs.Mount) {
	t.Helper()
	root := t.TempDir()
	if err := os.WriteFile(root+"/hello", []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := fsgofer.OpenProcSelfFD("/proc/self/fd"); err != nil {
		t.Fatal(err)
	}
	client, serverSocket, err := unet.SocketPair(false)
	if err != nil {
		t.Fatal(err)
	}
	server := lisafs.NewServer()
	config := &fsgofer.Config{RUID: os.Getuid(), EUID: os.Geteuid(), RGID: os.Getgid(), EGID: os.Getegid()}
	connection, err := server.CreateConnection(serverSocket, root, fsgofer.ConnectionOpts(readonly), fsgofer.NewConnectionImpl(config))
	if err != nil {
		t.Fatal(err)
	}
	server.StartConnection(connection)
	var runtime *Runtime
	defer func() {
		if runtime != nil {
			runtime.Close()
		}
		_ = client.Close()
		server.Wait()
		server.Destroy()
	}()
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{
			User: specs.User{UID: 0, GID: 0},
			Cwd:  "/", Args: []string{"/hello"},
		},
		Root: &specs.Root{Path: root, Readonly: readonly},
		Mounts: []specs.Mount{
			{Type: "proc", Source: "proc", Destination: "/proc"},
			{Type: "devtmpfs", Source: "devtmpfs", Destination: "/dev"},
			{Type: "devpts", Source: "devpts", Destination: "/dev/pts"},
			{Type: "tmpfs", Source: "tmpfs", Destination: "/tmp"},
		},
	}
	spec.Mounts = append(spec.Mounts, extraMounts...)
	runtime, err = New(p, spec, 1, nil, assets.New(), nil)
	if err != nil {
		t.Fatal(err)
	}
	stdio := [3]int{}
	for i := range stdio {
		stdio[i], err = unix.Open("/dev/null", unix.O_RDWR|unix.O_CLOEXEC, 0)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = unix.Close(stdio[i]) }()
	}
	if err := runtime.Stage("boot-probe", []GoferMount{{FD: client.FD()}}, stdio); err != nil {
		t.Fatal(err)
	}
	if runtime.rootMount == nil || runtime.fdTable == nil {
		t.Fatal("根 gofer 或 stdio FDTable 未装配")
	}
	ctx := runtime.Kernel.SupervisorContext()
	rootDentry := runtime.rootMount.Root(ctx)
	defer rootDentry.DecRef(ctx)
	operation := &vfs.PathOperation{
		Root: rootDentry, Start: rootDentry, Path: fspath.Parse("/hello"),
	}
	file, err := runtime.Kernel.VFS().OpenAt(ctx, runtime.SetupCreds, operation,
		&vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatal(err)
	}
	defer file.DecRef(ctx)
	var contents [7]byte
	n, err := file.PRead(ctx, usermem.BytesIOSequence(contents[:]), 0, vfs.ReadOptions{})
	if err != nil || n != int64(len(contents)) || string(contents[:]) != "rosetta" {
		t.Fatalf("gofer 根文件读取失败: %q n=%d err=%v", contents, n, err)
	}
	statusPath := &vfs.PathOperation{Root: rootDentry, Start: rootDentry,
		Path: fspath.Parse("/proc/sys/fs/binfmt_misc/status")}
	status, err := runtime.Kernel.VFS().OpenAt(ctx, runtime.SetupCreds, statusPath,
		&vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatalf("binfmt_misc 管理文件未挂载: %v", err)
	}
	defer status.DecRef(ctx)
	var statusText [8]byte
	n, err = status.PRead(ctx, usermem.BytesIOSequence(statusText[:]), 0, vfs.ReadOptions{})
	if err != nil || n != 8 || string(statusText[:]) != "enabled\n" {
		t.Fatalf("binfmt_misc 状态错误: %q n=%d err=%v", statusText, n, err)
	}
	if verify != nil {
		verify(runtime, root)
	}
}

func TestInitialNamespaceAndOCIIdentity(t *testing.T) {
	for _, uid := range []uint32{0, 1000, 100000} {
		spec := &specs.Spec{Process: &specs.Process{User: specs.User{UID: uid, GID: uid, AdditionalGids: []uint32{1234}}}}
		ns, root, setup, task, err := containerCredentials(spec)
		if err != nil {
			t.Fatal(err)
		}
		if ns != ns.Root() || root.UserNamespace != ns || setup.UserNamespace != ns || task.UserNamespace != ns || task.EffectiveKUID != auth.KUID(uid) || task.EffectiveKGID != auth.KGID(uid) || !task.InGroup(auth.KGID(1234)) {
			t.Fatalf("OCI identity is not in the initial virtual namespace: %+v", task)
		}
	}
	for _, linuxSpec := range []*specs.Linux{
		{UIDMappings: []specs.LinuxIDMapping{{ContainerID: 0, HostID: 1000, Size: 1}}},
		{GIDMappings: []specs.LinuxIDMapping{{ContainerID: 0, HostID: 1000, Size: 1}}},
		{Namespaces: []specs.LinuxNamespace{{Type: specs.UserNamespace}}},
	} {
		if _, _, _, _, err := containerCredentials(&specs.Spec{Linux: linuxSpec, Process: &specs.Process{}}); err == nil {
			t.Fatal("host user namespace request accepted")
		}
	}
}
