//go:build linux

package interop_test

import (
	"bufio"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot/boottest"
	"github.com/bazelbuild/rules_go/go/runfiles"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/memutil"
	"gvisor.dev/gvisor/pkg/metric"
	"gvisor.dev/gvisor/pkg/rand"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/dev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/host"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/kernel/sched"
	"gvisor.dev/gvisor/pkg/sentry/limits"
	"gvisor.dev/gvisor/pkg/sentry/loader"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	sentrytime "gvisor.dev/gvisor/pkg/sentry/time"
	"gvisor.dev/gvisor/pkg/sentry/usage"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/waiter"
)

var initGlobalsOnce sync.Once

func ensureGlobalsInit(t *testing.T) {
	t.Helper()
	var initErr error
	initGlobalsOnce.Do(func() {
		cpuid.Initialize()
		if err := rand.Init(); err != nil {
			initErr = err
			return
		}
		if err := usage.Init(); err != nil {
			initErr = err
			return
		}
		initErr = metric.Initialize()
	})
	if initErr != nil {
		t.Fatalf("init gVisor globals: %v", initErr)
	}
}

func newTestMemoryFile(t *testing.T) *pgalloc.MemoryFile {
	t.Helper()
	fd, err := memutil.CreateMemFD("asl-interop-mem", 0)
	if err != nil {
		t.Fatalf("CreateMemFD: %v", err)
	}
	file := os.NewFile(uintptr(fd), "asl-interop-mem")
	mem, err := pgalloc.NewMemoryFile(file, pgalloc.MemoryFileOpts{})
	if err != nil {
		_ = file.Close()
		t.Fatalf("NewMemoryFile: %v", err)
	}
	mem.MarkSavable()
	return mem
}

type interopEnv struct {
	kernel *kernel.Kernel
	creds  *auth.Credentials
	mns    *vfs.MountNamespace
	root   vfs.VirtualDentry
	task   *kernel.Task
}

func newInteropEnv(t *testing.T, register func(k *kernel.Kernel) error) *interopEnv {
	t.Helper()
	ensureGlobalsInit(t)

	memory := newTestMemoryFile(t)
	k := &kernel.Kernel{Platform: boottest.StubPlatform{Name: "interop-test", MaxUserEnd: 1 << 47}}
	k.SetMemoryFile(memory)

	vdso, err := loader.PrepareVDSO(memory)
	if err != nil {
		memory.Destroy()
		t.Fatalf("PrepareVDSO: %v", err)
	}
	userNS := auth.NewRootUserNamespace()
	creds := auth.NewRootCredentials(userNS)
	timekeeper := kernel.NewTimekeeper()
	params := kernel.NewVDSOParamPage(memory, vdso.ParamPage.FileRange())
	timekeeper.SetClocks(sentrytime.NewCalibratedClocks(false), params)

	if err := k.Init(kernel.InitKernelArgs{
		FeatureSet:           cpuid.HostFeatureSet().Fixed(),
		Timekeeper:           timekeeper,
		RootUserNamespace:    userNS,
		RootNetworkNamespace: inet.NewRootNamespace(nil, nil, userNS),
		ApplicationCores:     1,
		Vdso:                 vdso,
		VdsoParams:           params,
		RootUTSNamespace:     kernel.NewUTSNamespace("interop", "(none)", userNS),
		RootIPCNamespace:     kernel.NewIPCNamespace(userNS),
		RootPIDNamespace:     kernel.NewRootPIDNamespace(userNS),
		MaxFDLimit:           kernel.MaxFdLimit,
		Cgroup2FSInit:        cgroup2fs.NewFilesystem,
	}); err != nil {
		memory.Destroy()
		t.Fatalf("Kernel.Init: %v", err)
	}

	vfsObj := k.VFS()
	vfsObj.MustRegisterFilesystemType(dev.Name, &dev.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	vfsObj.MustRegisterFilesystemType(tmpfs.Name, &tmpfs.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{AllowUserMount: true, AllowUserList: true})
	hostFS, err := host.NewFilesystem(vfsObj)
	if err != nil {
		t.Fatalf("host.NewFilesystem: %v", err)
	}
	ctx := k.SupervisorContext()
	k.SetHostMount(vfsObj.NewDisconnectedMount(hostFS, nil, &vfs.MountOptions{}))
	hostFS.DecRef(ctx)

	if register != nil {
		if err := register(k); err != nil {
			k.Release()
			t.Fatalf("register devices: %v", err)
		}
	}

	mns, err := vfsObj.NewMountNamespace(ctx, creds, "", dev.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	}, k)
	if err != nil {
		k.Release()
		t.Fatalf("NewMountNamespace(dev): %v", err)
	}
	root := mns.Root(ctx)

	pidNS := k.RootPIDNamespace()
	pidNS.IncRef()
	utsNS := k.RootUTSNamespace()
	utsNS.IncRef()
	ipcNS := k.RootIPCNamespace()
	ipcNS.IncRef()
	netNS := k.RootNetworkNamespace()
	netNS.IncRef()
	cgroupNS := k.NewCgroupNamespace(ctx, k.Cgroup2FS().RootCgroup(), userNS)
	fdTable := k.NewFDTable()
	tg := k.NewThreadGroup(pidNS, kernel.NewSignalHandlers(), linux.SIGCHLD, limits.NewLimitSet())
	fsCtx := kernel.NewFSContext(root, root, 0)
	mns.IncRef()

	task, err := k.TaskSet().NewTask(ctx, &kernel.TaskConfig{
		Kernel:           k,
		ThreadGroup:      tg,
		TaskImage:        &kernel.TaskImage{Name: "interop"},
		FSContext:        fsCtx,
		FDTable:          fdTable,
		Credentials:      creds,
		AllowedCPUMask:   sched.NewFullCPUSet(1),
		NetworkNamespace: netNS,
		UTSNamespace:     utsNS,
		IPCNamespace:     ipcNS,
		CgroupNamespace:  cgroupNS,
		MountNamespace:   mns,
		UserCounters:     k.GetUserCounters(creds.RealKUID),
		ContainerID:      "interop",
		Origin:           kernel.OriginExec,
		Personality:      linux.PER_LINUX,
	})
	if err != nil {
		tg.Release(ctx)
		root.DecRef(ctx)
		mns.DecRef(ctx)
		k.Release()
		t.Fatalf("NewTask: %v", err)
	}

	t.Cleanup(func() {
		root.DecRef(ctx)
		mns.DecRef(ctx)
		k.Release()
	})
	return &interopEnv{
		kernel: k,
		creds:  creds,
		mns:    mns,
		root:   root,
		task:   task,
	}
}

func (e *interopEnv) openDev(t *testing.T, devPath string) *vfs.FileDescription {
	t.Helper()
	ctx := e.kernel.SupervisorContext()
	fd, err := e.kernel.VFS().OpenAt(ctx, e.creds, &vfs.PathOperation{
		Root:  e.root,
		Start: e.root,
		Path:  fspath.Parse(devPath),
	}, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open %s: %v", devPath, err)
	}
	return fd
}

func waitEvent(t *testing.T, fd *vfs.FileDescription, events waiter.EventMask, label string, trigger func()) {
	t.Helper()
	w, ch := waiter.NewChannelEntry(events)
	if err := fd.EventRegister(&w); err != nil {
		t.Fatalf("EventRegister(%s): %v", label, err)
	}
	defer fd.EventUnregister(&w)
	trigger()
	select {
	case <-ch:
	case <-time.After(3 * time.Second):
		t.Fatalf("timed out waiting for %s", label)
	}
}

func findRunfile(t *testing.T, rel string) string {
	t.Helper()
	path, err := runfiles.Rlocation(rel)
	if err != nil {
		t.Fatalf("runfiles.Rlocation(%q): %v", rel, err)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatalf("interop runfile %q (%s): %v", rel, path, err)
	}
	return path
}

type rustInteropServer struct {
	sockPath string
	cmd      *exec.Cmd
	stdin    io.WriteCloser
	lines    <-chan string
	quitCmd  string
	mu       sync.Mutex
	done     bool
}

func startRustServer(t *testing.T, runfilesRel, sockPath, quitCmd string) *rustInteropServer {
	t.Helper()
	bin := findRunfile(t, runfilesRel)
	cmd := exec.Command(bin, sockPath)
	cmd.Stderr = os.Stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatalf("stdin pipe: %v", err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatalf("stdout pipe: %v", err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatalf("start %s: %v", filepath.Base(runfilesRel), err)
	}

	lines := make(chan string, 16)
	go func() {
		defer close(lines)
		sc := bufio.NewScanner(stdout)
		for sc.Scan() {
			lines <- sc.Text()
		}
	}()

	srv := &rustInteropServer{
		sockPath: sockPath,
		cmd:      cmd,
		stdin:    stdin,
		lines:    lines,
		quitCmd:  quitCmd,
	}
	t.Cleanup(srv.Close)

	select {
	case line, ok := <-lines:
		if !ok || strings.TrimSpace(line) != "READY" {
			t.Fatalf("unexpected %s banner: %q (ok=%v)", filepath.Base(runfilesRel), line, ok)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for %s READY", filepath.Base(runfilesRel))
	}
	return srv
}

func (s *rustInteropServer) Close() {
	s.mu.Lock()
	if s.done {
		s.mu.Unlock()
		return
	}
	s.done = true
	s.mu.Unlock()
	if s.quitCmd != "" {
		_, _ = io.WriteString(s.stdin, s.quitCmd)
	}
	_ = s.stdin.Close()
	_ = s.cmd.Wait()
}

func (s *rustInteropServer) sendCmd(t *testing.T, cmd string) {
	t.Helper()
	if _, err := io.WriteString(s.stdin, cmd); err != nil {
		t.Fatalf("write %q to interop server: %v", strings.TrimSpace(cmd), err)
	}
}

func (s *rustInteropServer) readLine(t *testing.T) string {
	t.Helper()
	select {
	case line, ok := <-s.lines:
		if !ok {
			t.Fatal("interop server closed stdout unexpectedly")
		}
		return line
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for interop server reply")
		return ""
	}
}
