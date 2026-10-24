//go:build linux || android

package boot

import (
	"fmt"
	"os"
	goruntime "runtime"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/appfs"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/lisafs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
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

func TestInitialNetworkInterfaces(t *testing.T) {
	net, err := newNetworkStack(false, 4)
	if err != nil {
		t.Fatal(err)
	}
	defer net.Destroy()
	names := make(map[string]bool)
	for _, nic := range net.Stack.NICInfo() {
		names[nic.Name] = true
	}
	for _, name := range []string{"lo", "eth0", "eth1", "eth2", "eth3"} {
		if !names[name] {
			t.Fatalf("missing interface %s: %v", name, names)
		}
	}
	for _, route := range net.Stack.GetRouteTable() {
		if route.NIC != linux.LOOPBACK_IFINDEX {
			t.Fatalf("extra NIC gained a route: %+v", route)
		}
	}
	child, err := (networkFactory{}).CreateStack()
	if err != nil {
		t.Fatal(err)
	}
	defer child.Destroy()
	interfaces := child.Interfaces()
	if len(interfaces) != 1 || interfaces[linux.LOOPBACK_IFINDEX].Name != "lo" {
		t.Fatalf("new network namespace inherited interfaces: %v", interfaces)
	}
}

func TestStageCgroupControllers(t *testing.T) {
	bootProbePlatform{}.stageGoferRoot(t, false, func(r *Runtime, _ string) {
		groups, err := r.initialCgroups()
		if err != nil || len(groups) != len(kernel.CgroupCtrls) {
			t.Fatalf("initial controller membership: %v %v", groups, err)
		}
		for group := range groups {
			if group.Path() != "/boot-probe" {
				t.Fatalf("initial group is %q", group.Path())
			}
		}
		ctx := r.Kernel.SupervisorContext()
		root := r.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		for _, ctrl := range kernel.CgroupCtrls {
			operation := &vfs.PathOperation{Root: root, Start: root,
				Path: fspath.Parse("/sys/fs/cgroup/" + string(ctrl) + "/cgroup.procs")}
			file, err := r.Kernel.VFS().OpenAt(ctx, r.SetupCreds, operation, &vfs.OpenOptions{Flags: linux.O_RDONLY})
			if err != nil {
				t.Fatalf("controller %s is not mounted: %v", ctrl, err)
			}
			file.DecRef(ctx)
		}
	}, specs.Mount{Type: "cgroup", Destination: "/sys/fs/cgroup", Options: []string{"ro"}})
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

func newBootProbeRuntime(t *testing.T, p platform.Platform, root string, readonly bool, resources assets.Resources, backend gofer.FileBackend, extraMounts ...specs.Mount) *Runtime {
	t.Helper()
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
	runtime, err := New(p, spec, 1, nil, resources, backend)
	if err != nil {
		t.Fatal(err)
	}
	return runtime
}

func bootProbeStdio(t *testing.T) [3]int {
	t.Helper()
	var stdio [3]int
	for i := range stdio {
		fd, err := unix.Open("/dev/null", unix.O_RDWR|unix.O_CLOEXEC, 0)
		if err != nil {
			t.Fatal(err)
		}
		stdio[i] = fd
		t.Cleanup(func() { _ = unix.Close(fd) })
	}
	return stdio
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
	config := &fsgofer.Config{DonateMountPointFD: true, RUID: os.Getuid(), EUID: os.Geteuid(), RGID: os.Getgid(), EGID: os.Getegid()}
	resources := assets.New()
	var fileBackend gofer.FileBackend
	connectionImpl := fsgofer.NewConnectionImpl(config)
	if goruntime.GOOS == "android" {
		// Android mounts use the product backend; Linux also exercises the
		// upstream default without an injected FileBackend.
		files, err := appfs.Open(t.TempDir(), resources)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = files.Close() }()
		fileBackend = files
		source, err := files.ResolveMount(root, readonly)
		if err != nil {
			t.Fatal(err)
		}
		defer source.Close()
		connectionImpl = files.Connection(config, source)
	}
	connection, err := server.CreateConnection(serverSocket, root, fsgofer.ConnectionOpts(readonly), connectionImpl)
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
	runtime = newBootProbeRuntime(t, p, root, readonly, resources, fileBackend, extraMounts...)
	stdio := bootProbeStdio(t)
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

func TestNTSyncDeviceInDevtmpfs(t *testing.T) {
	bootProbePlatform{}.stageGoferRoot(t, false, func(r *Runtime, _ string) {
		ctx := r.Kernel.SupervisorContext()
		root := r.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		path := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/ntsync")}
		first, err := r.Kernel.VFS().OpenAt(ctx, r.SetupCreds, path, &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		defer first.DecRef(ctx)
		second, err := r.Kernel.VFS().OpenAt(ctx, r.SetupCreds, path, &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		defer second.DecRef(ctx)
		if first.Impl() == second.Impl() {
			t.Fatal("separate opens share an ntsync instance")
		}
		stat, err := first.Stat(ctx, vfs.StatOptions{Mask: linux.STATX_MODE})
		if err != nil || stat.Mode&linux.S_IFMT != linux.S_IFCHR || stat.Mode&0o777 != 0o666 {
			t.Fatalf("ntsync device metadata: %+v %v", stat, err)
		}
	})
}
