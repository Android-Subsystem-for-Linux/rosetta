//go:build linux || android

package boot

import (
	"archive/tar"
	"bytes"
	stdcontext "context"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/assets"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/hostos"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/usage"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/usermem"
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
func (bootProbePlatform) NewAddressSpace(platform.AddressSpaceOptions) (platform.AddressSpace, error) {
	return nil, fmt.Errorf("探针不执行客体代码")
}

type bootProbeContext struct {
	platform.NoCPUNumbers
}

func (bootProbeContext) Switch(context.Context, platform.MemoryManager, *arch.Context64, int32) (*linux.SignalInfo, hostarch.AccessType, error) {
	return nil, hostarch.NoAccess, platform.ErrContextInterrupt
}
func (bootProbeContext) PullFullState(platform.AddressSpace, *arch.Context64) error { return nil }
func (bootProbeContext) FullStateChanged()                                          {}
func (bootProbeContext) Interrupt()                                                 {}
func (bootProbeContext) Preempt()                                                   {}
func (bootProbeContext) Release()                                                   {}
func (bootProbeContext) PrepareSleep()                                              {}
func (bootProbeContext) PrepareUninterruptibleSleep()                               {}
func (bootProbeContext) PrepareStop()                                               {}
func (bootProbeContext) PrepareExecve()                                             {}
func (bootProbeContext) PrepareExit()                                               {}

func (bootProbePlatform) NewContext(context.Context) platform.Context { return bootProbeContext{} }
func (bootProbePlatform) SeccompInfo() platform.SeccompInfo {
	return platform.StaticSeccompInfo{PlatformName: "boot-probe"}
}
func (bootProbePlatform) ConcurrencyCount() int { return 1 }

func TestInitialNetworkInterfaces(t *testing.T) {
	net, err := (&networkConfig{loopbackUp: true, extraNICs: 4}).newStack(false)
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
	child, err := (&networkFactory{}).CreateStack()
	if err != nil {
		t.Fatal(err)
	}
	defer child.Destroy()
	interfaces := child.Interfaces()
	if len(interfaces) != 1 || interfaces[linux.LOOPBACK_IFINDEX].Name != "lo" {
		t.Fatalf("new network namespace inherited interfaces: %v", interfaces)
	}
}

func TestRestoredLoopbackAcceptsTCP(t *testing.T) {
	config := networkConfig{loopbackUp: true}
	network, err := config.newStack(false)
	if err != nil {
		t.Fatal(err)
	}
	defer network.Destroy()
	// The netstack serializer omits the iptables object.
	network.Stack.SetIPTables(nil)
	network.ResetConfig()
	if err := config.ConfigureNetwork(network); err != nil {
		t.Fatal(err)
	}
	address := tcpip.FullAddress{Addr: header.IPv4Loopback}
	listener, err := gonet.ListenTCP(network.Stack, address, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = listener.Close() }()
	address.Port = uint16(listener.Addr().(*net.TCPAddr).Port)
	ctx, cancel := stdcontext.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	client, err := gonet.DialContextTCP(ctx, network.Stack, address, ipv4.ProtocolNumber)
	if err != nil {
		t.Fatal(err)
	}
	if err := client.Close(); err != nil {
		t.Fatal(err)
	}
}

func TestStageCgroupControllers(t *testing.T) {
	bootProbePlatform{}.stageDecorFSRoot(t, false, func(r *Runtime, _ string) {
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
			file, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, operation, &vfs.OpenOptions{Flags: linux.O_RDONLY})
			if err != nil {
				t.Fatalf("controller %s is not mounted: %v", ctrl, err)
			}
			file.DecRef(ctx)
		}
	}, specs.Mount{Type: "cgroup", Destination: "/sys/fs/cgroup", Options: []string{"ro"}})
}

func TestStageReadonlyDecorFSRoot(t *testing.T) {
	bootProbePlatform{}.stageDecorFSRoot(t, true, nil)
}

func TestFailedInitKeepsRuntimeMountReference(t *testing.T) {
	bootProbePlatform{}.stageDecorFSRoot(t, false, func(runtime *Runtime, _ string) {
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

func newBootProbeRuntime(t testing.TB, p platform.Platform, root string, readonly bool, resources assets.Resources, dataDir string, extraMounts ...specs.Mount) *Runtime {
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
			// The tmpfs that Docker mounts on /dev.
			{Type: "tmpfs", Source: "tmpfs", Destination: "/dev", Options: []string{"nosuid", "strictatime", "mode=755", "size=65536k"}},
			{Type: "devpts", Source: "devpts", Destination: "/dev/pts"},
			{Type: "tmpfs", Source: "tmpfs", Destination: "/tmp"},
		},
	}
	spec.Mounts = append(spec.Mounts, extraMounts...)
	mountOptions, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	runtime, err := New(p, spec, 1, nil, resources, dataDir, mountOptions)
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

func (p bootProbePlatform) stageDecorFSRoot(t *testing.T, readonly bool, verify func(*Runtime, string), extraMounts ...specs.Mount) {
	t.Helper()
	p.stageDecorFSRootWithDataDir(t, t.TempDir(), readonly, verify, extraMounts...)
}

func (p bootProbePlatform) stageDecorFSRootWithDataDir(t *testing.T, dataDir string, readonly bool, verify func(*Runtime, string), extraMounts ...specs.Mount) {
	t.Helper()
	root := t.TempDir()
	if err := os.WriteFile(root+"/hello", []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	resources := testCoreResources(t)
	runtime := newBootProbeRuntime(t, p, root, readonly, resources, dataDir, extraMounts...)
	defer runtime.Close()
	stdio := bootProbeStdio(t)
	if err := runtime.Stage("boot-probe", stdio); err != nil {
		t.Fatal(err)
	}
	ctx := runtime.Kernel.SupervisorContext()
	rootDentry := runtime.rootMount.Root(ctx)
	defer rootDentry.DecRef(ctx)
	operation := &vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse("/hello")}
	file, err := runtime.Kernel.VFS().OpenAt(ctx, runtime.RootCreds, operation, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatal(err)
	}
	defer file.DecRef(ctx)
	var contents [7]byte
	n, err := file.PRead(ctx, usermem.BytesIOSequence(contents[:]), 0, vfs.ReadOptions{})
	if err != nil || n != int64(len(contents)) || string(contents[:]) != "rosetta" {
		t.Fatalf("decorfs 根文件读取失败: %q n=%d err=%v", contents, n, err)
	}
	statusPath := &vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse("/proc/sys/fs/binfmt_misc/status")}
	status, err := runtime.Kernel.VFS().OpenAt(ctx, runtime.RootCreds, statusPath, &vfs.OpenOptions{Flags: linux.O_RDONLY})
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
	spec := &specs.Spec{Process: &specs.Process{User: specs.User{UID: 1000, GID: 1000, AdditionalGids: []uint32{1234}}}}
	ns := auth.NewRootUserNamespace()
	root, task, err := containerCredentials(spec, ns)
	if err != nil {
		t.Fatal(err)
	}
	if root.UserNamespace != ns || task.UserNamespace != ns || task.EffectiveKUID != 1000 || task.EffectiveKGID != 1000 || !task.InGroup(1234) {
		t.Fatalf("OCI identity is not in the initial virtual namespace: %+v", task)
	}
}

func TestDevHasDevicesAndStdioLinks(t *testing.T) {
	bootProbePlatform{}.stageDecorFSRoot(t, false, func(r *Runtime, _ string) {
		ctx := r.Kernel.SupervisorContext()
		root := r.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		at := func(name string) *vfs.PathOperation {
			return &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(name)}
		}
		target, err := r.Kernel.VFS().ReadlinkAt(ctx, r.RootCreds, at("/dev/stdout"))
		if err != nil || target != "/proc/self/fd/1" {
			t.Fatalf("/dev/stdout links to %q: %v", target, err)
		}
		stat, err := r.Kernel.VFS().StatAt(ctx, r.RootCreds, at("/dev/null"), &vfs.StatOptions{Mask: linux.STATX_MODE})
		if err != nil || stat.Mode&linux.S_IFMT != linux.S_IFCHR {
			t.Fatalf("/dev/null: %+v %v", stat, err)
		}
	})
}

func TestNTSyncDeviceInDevtmpfs(t *testing.T) {
	bootProbePlatform{}.stageDecorFSRoot(t, false, func(r *Runtime, _ string) {
		ctx := r.Kernel.SupervisorContext()
		root := r.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		path := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/ntsync")}
		first, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, path, &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		defer first.DecRef(ctx)
		second, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, path, &vfs.OpenOptions{Flags: linux.O_RDONLY})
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

func readMeminfoFirstLine(t *testing.T, r *Runtime, root vfs.VirtualDentry) string {
	t.Helper()
	ctx := r.Kernel.SupervisorContext()
	pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/proc/meminfo")}
	file, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, pop, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatal(err)
	}
	defer file.DecRef(ctx)
	buf := make([]byte, 512)
	n, err := file.PRead(ctx, usermem.BytesIOSequence(buf), 0, vfs.ReadOptions{})
	if err != nil || n == 0 {
		t.Fatalf("read /proc/meminfo: n=%d err=%v", n, err)
	}
	firstLine, _, _ := strings.Cut(string(buf[:n]), "\n")
	return firstLine
}

func TestTotalMemoryReporting(t *testing.T) {
	origMin, origMax := usage.MinimumTotalMemoryBytes, usage.MaximumTotalMemoryBytes
	t.Cleanup(func() {
		usage.MinimumTotalMemoryBytes = origMin
		usage.MaximumTotalMemoryBytes = origMax
	})
	hostMem, err := hostos.TotalSystemMemory()
	if err != nil {
		t.Fatal(err)
	}
	belowHost := min(int64(512<<20), int64(hostMem/2))
	aboveHost := int64(hostMem) + (1 << 30)
	cases := []struct {
		name     string
		limit    *int64
		wantMem  uint64
		checkTmp bool
	}{
		{name: "unlimited", wantMem: hostMem, checkTmp: true},
		{name: "below-host", limit: &belowHost, wantMem: uint64(belowHost)},
		{name: "above-host", limit: &aboveHost, wantMem: hostMem},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			spec := &specs.Spec{
				Version: "1.0.2",
				Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/", Args: []string{"/bin/true"}},
				Root:    &specs.Root{Path: t.TempDir()},
				Mounts: []specs.Mount{
					{Type: "proc", Source: "proc", Destination: "/proc"},
					{Type: "tmpfs", Source: "tmpfs", Destination: "/tmp"},
				},
			}
			if tc.limit != nil {
				spec.Linux = &specs.Linux{Resources: &specs.LinuxResources{Memory: &specs.LinuxMemory{Limit: tc.limit}}}
			}
			sources, err := SourcesForSpec(spec, nil)
			if err != nil {
				t.Fatal(err)
			}
			r, err := New(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), sources)
			if err != nil {
				t.Fatal(err)
			}
			defer r.Close()
			if err := r.Stage("mem-probe", bootProbeStdio(t)); err != nil {
				t.Fatal(err)
			}
			ctx := r.Kernel.SupervisorContext()
			root := r.rootMount.Root(ctx)
			defer root.DecRef(ctx)
			wantLine := fmt.Sprintf("MemTotal:       %8d kB", tc.wantMem/1024)
			if gotLine := readMeminfoFirstLine(t, r, root); gotLine != wantLine {
				t.Fatalf("MemTotal = %q, want %q", gotLine, wantLine)
			}
			if tc.checkTmp {
				tmpPop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/tmp")}
				statfs, err := r.Kernel.VFS().StatFSAt(ctx, r.RootCreds, tmpPop)
				if err != nil {
					t.Fatal(err)
				}
				gotBytes := statfs.Blocks * uint64(statfs.BlockSize)
				wantBytes := (hostMem / 2) &^ uint64(hostarch.PageSize-1)
				if gotBytes != wantBytes {
					t.Fatalf("/tmp size = %d bytes, want %d bytes", gotBytes, wantBytes)
				}
			}
		})
	}
}

type deathProbeAddressSpace struct {
	platform.NoAddressSpaceIO
}

func (*deathProbeAddressSpace) MapFile(hostarch.Addr, memmap.File, memmap.FileRange, hostarch.AccessType, bool) error {
	return nil
}
func (*deathProbeAddressSpace) Unmap(hostarch.Addr, uint64) {}
func (*deathProbeAddressSpace) Release()                    {}
func (*deathProbeAddressSpace) PreFork()                    {}
func (*deathProbeAddressSpace) PostFork()                   {}
func (*deathProbeAddressSpace) PrepareForPtrace(context.Context, platform.MemoryManager) error {
	return nil
}
func (*deathProbeAddressSpace) UserModifiedGS(context.Context, platform.MemoryManager) error {
	return nil
}

type deathNotifierProbePlatform struct {
	bootProbePlatform
	cb atomic.Pointer[func(platform.AddressSpace)]
}

func (p *deathNotifierProbePlatform) SetAddressSpaceDiedCallback(fn func(platform.AddressSpace)) {
	if fn == nil {
		p.cb.Store(nil)
		return
	}
	p.cb.Store(&fn)
}

func TestAddressSpaceDeathCallbackWiredAndClearedOnClose(t *testing.T) {
	plat := &deathNotifierProbePlatform{}
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/", Args: []string{"/bin/true"}},
		Root:    &specs.Root{Path: t.TempDir()},
	}
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := New(plat, spec, 1, nil, testCoreResources(t), t.TempDir(), sources)
	if err != nil {
		t.Fatal(err)
	}
	cb := plat.cb.Load()
	if cb == nil || *cb == nil {
		r.Close()
		t.Fatal("Runtime did not wire SetAddressSpaceDiedCallback")
	}
	// Invoking callback with an unmatched AddressSpace must be a safe no-op.
	(*cb)(&deathProbeAddressSpace{})
	r.Close()
	if plat.cb.Load() != nil {
		t.Fatal("Runtime.Close did not clear SetAddressSpaceDiedCallback")
	}
}

func TestExtractToDirConfinesSymlinksUnderDestination(t *testing.T) {
	rootDir := t.TempDir()
	destDir := filepath.Join(rootDir, "dest")
	if err := os.MkdirAll(destDir, 0o755); err != nil {
		t.Fatal(err)
	}
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/", Args: []string{"/bin/true"}},
		Root:    &specs.Root{Path: rootDir},
	}
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := New(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), sources)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Stage("extract-confine", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()

	// Build a tar with an absolute escape symlink and a relative "../" escape
	// symlink, then write regular files through both.
	var archive bytes.Buffer
	tw := tar.NewWriter(&archive)
	entries := []struct {
		hdr  tar.Header
		body string
	}{
		{hdr: tar.Header{Name: "abslink", Typeflag: tar.TypeSymlink, Linkname: "/"}},
		{hdr: tar.Header{Name: "abslink/escaped-abs", Typeflag: tar.TypeReg, Mode: 0o644, Size: 3}, body: "abs"},
		{hdr: tar.Header{Name: "rellink", Typeflag: tar.TypeSymlink, Linkname: "../../.."}},
		{hdr: tar.Header{Name: "rellink/escaped-rel", Typeflag: tar.TypeReg, Mode: 0o644, Size: 3}, body: "rel"},
	}
	for _, e := range entries {
		if err := tw.WriteHeader(&e.hdr); err != nil {
			t.Fatal(err)
		}
		if e.body != "" {
			if _, err := tw.Write([]byte(e.body)); err != nil {
				t.Fatal(err)
			}
		}
	}
	if err := tw.Close(); err != nil {
		t.Fatal(err)
	}

	res, err := r.ExtractToDir(stdcontext.Background(), "/dest", nil, bytes.NewReader(archive.Bytes()))
	if err != nil {
		t.Fatalf("ExtractToDir: %v", err)
	}
	if res == nil || res.GetStatus() != 1 { // FILE_STATUS_OK
		t.Fatalf("ExtractToDir status = %v", res)
	}
	// Neither file may escape above /dest into rootDir.
	for _, outside := range []string{"escaped-abs", "escaped-rel"} {
		if _, err := os.Stat(filepath.Join(rootDir, outside)); !os.IsNotExist(err) {
			t.Fatalf("tar symlink escaped destination: %s exists (err=%v)", outside, err)
		}
		if data, err := os.ReadFile(filepath.Join(destDir, outside)); err != nil || len(data) != 3 {
			t.Fatalf("confined file %s missing under dest: data=%q err=%v", outside, data, err)
		}
	}
}

func TestCheckpointDoesNotDeadlockWithInFlightKernelIO(t *testing.T) {
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/", Args: []string{"/bin/true"}},
		Root:    &specs.Root{Path: t.TempDir()},
	}
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := New(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), sources)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Stage("ckpt-deadlock", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}

	// Mark started so Checkpoint reaches kernelIO cancellation/wait.
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()

	ioCtx, finish, err := r.beginKernelIO(stdcontext.Background())
	if err != nil {
		t.Fatalf("beginKernelIO: %v", err)
	}
	// In-flight kernelIO goroutine waits until Checkpoint cancels ioCtx, then
	// acquires r.mu (just like containerMountNamespace in ReadFile/ExtractToDir)
	// before calling finish(). Previously this caused an AB-BA deadlock.
	ioDone := make(chan struct{})
	go func() {
		defer close(ioDone)
		defer finish()
		<-ioCtx.Done()
		r.mu.Lock()
		// Re-check beginKernelIOLocked rejects new I/O while checkpointing.
		_, _, nestedErr := r.beginKernelIOLocked(stdcontext.Background())
		r.mu.Unlock()
		if nestedErr == nil {
			t.Error("expected beginKernelIOLocked to fail while checkpointing")
		}
	}()

	ckptDone := make(chan error, 1)
	go func() {
		var out bytes.Buffer
		ckptDone <- r.Checkpoint(&out, func() error { return nil }, nil, true)
	}()

	select {
	case <-ioDone:
	case <-time.After(5 * time.Second):
		t.Fatal("AB-BA deadlock between Checkpoint and in-flight kernelIO acquiring r.mu")
	}
	select {
	case <-ckptDone:
	case <-time.After(5 * time.Second):
		t.Fatal("Checkpoint hung after in-flight kernelIO finished")
	}
	// Restore started=false so Close does not wait on a non-existent init task.
	r.mu.Lock()
	r.started = false
	r.mu.Unlock()
}
