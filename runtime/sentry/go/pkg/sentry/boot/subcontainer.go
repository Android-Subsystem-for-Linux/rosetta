//go:build linux || android

package boot

import (
	stdcontext "context"
	"fmt"
	"os"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/nsfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/user"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/limits"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// SubcontainerOptions configures namespace sharing for a subcontainer added to
// an already-running multi-container Runtime.
type SubcontainerOptions struct {
	// SharePID names an existing container in the same Runtime whose PID
	// namespace this subcontainer joins. Empty allocates a new child PID
	// namespace under the root PID namespace.
	SharePID string
	// ShareIPC names an existing container in the same Runtime whose IPC
	// namespace this subcontainer joins. Empty allocates a new IPC namespace
	// unless the spec omits specs.IPCNamespace.
	ShareIPC string
}

type containerState struct {
	ID             string
	Spec           *specs.Spec
	TaskCreds      *auth.Credentials
	limits         *limits.LimitSet
	rootMount      *vfs.MountNamespace
	pidNS          *kernel.PIDNamespace
	utsNS          *kernel.UTSNamespace
	ipcNS          *kernel.IPCNamespace
	cgroupNS       *kernel.CgroupNamespace
	cgroup2        kernel.Cgroup2
	initTG         *kernel.ThreadGroup
	initTTY        *kernel.TTY
	fontsEnabled   bool
	caCertsEnabled bool
	started        bool
	exited         bool
	exitCode       int32
}

func (s *containerState) release(ctx context.Context) {
	if s.rootMount != nil {
		s.rootMount.DecRef(ctx)
		s.rootMount = nil
	}
	if s.pidNS != nil {
		s.pidNS.DecRef(ctx)
		s.pidNS = nil
	}
	if s.utsNS != nil {
		s.utsNS.DecRef(ctx)
		s.utsNS = nil
	}
	if s.ipcNS != nil {
		s.ipcNS.DecRef(ctx)
		s.ipcNS = nil
	}
	if s.cgroupNS != nil {
		s.cgroupNS.DecRef(ctx)
		s.cgroupNS = nil
	}
	s.cgroup2 = nil
}

func (s *containerState) tasksSnapshot() []*kernel.Task {
	if s.initTG == nil {
		return nil
	}
	var tasks []*kernel.Task
	s.initTG.ForEachTask(func(t *kernel.Task) bool {
		tasks = append(tasks, t)
		return true
	})
	return tasks
}

// mountNamespace returns a referenced mount namespace for this container,
// falling back to the initial rootMount when a multithreaded init's leader
// exited before its sibling threads.
func (s *containerState) mountNamespace() *vfs.MountNamespace {
	for _, t := range s.tasksSnapshot() {
		if mns := t.GetMountNamespace(); mns != nil {
			return mns
		}
	}
	if s.rootMount != nil {
		s.rootMount.IncRef()
		return s.rootMount
	}
	return nil
}

// cgroupNamespace returns a referenced cgroup namespace for this container,
// falling back to the retained initial cgroupNS if initTG's leader exited.
func (s *containerState) cgroupNamespace() *kernel.CgroupNamespace {
	for _, t := range s.tasksSnapshot() {
		if cgns := t.GetCgroupNamespace(); cgns != nil {
			return cgns
		}
	}
	if s.cgroupNS != nil {
		s.cgroupNS.IncRef()
		return s.cgroupNS
	}
	return nil
}

func (s *containerState) cgroup2Node() kernel.Cgroup2 {
	var fallback kernel.Cgroup2
	for _, t := range s.tasksSnapshot() {
		if t.MountNamespace() == nil {
			continue
		}
		if g := t.Cgroup2(); g != nil {
			if g.Path() != "/" {
				return g
			}
			if fallback == nil {
				fallback = g
			}
		}
	}
	if fallback != nil {
		return fallback
	}
	return s.cgroup2
}

func activeTask(tg *kernel.ThreadGroup) *kernel.Task {
	if tg == nil {
		return nil
	}
	var tasks []*kernel.Task
	tg.ForEachTask(func(t *kernel.Task) bool {
		tasks = append(tasks, t)
		return true
	})
	for _, t := range tasks {
		if t.MountNamespace() != nil {
			return t
		}
	}
	return nil
}

func (r *Runtime) requireKernelLocked() error {
	if !r.started || r.closed.Load() {
		return fmt.Errorf("boot: 容器 %q 未运行", r.ID)
	}
	return nil
}

func (r *Runtime) requireRunningLocked() error {
	_, err := r.requireContainerRunningLocked(r.ID)
	return err
}

func (r *Runtime) containerLocked(cid string) (*containerState, error) {
	if cid == "" || cid == r.ID {
		return &r.containerState, nil
	}
	sub := r.subs[cid]
	if sub == nil {
		return nil, fmt.Errorf("boot: 容器 %q 不存在", cid)
	}
	return sub, nil
}

func (r *Runtime) requireContainerRunningLocked(cid string) (*containerState, error) {
	if err := r.requireKernelLocked(); err != nil {
		return nil, err
	}
	view, err := r.containerLocked(cid)
	if err != nil {
		return nil, err
	}
	if !view.started || view.exited {
		return nil, fmt.Errorf("boot: 容器 %q 未运行", view.ID)
	}
	return view, nil
}

// RootMountNamespace returns a referenced handle to the root container's mount
// namespace, or nil before Stage completes. The caller must DecRef it.
func (r *Runtime) RootMountNamespace() *vfs.MountNamespace {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.rootMount == nil {
		return nil
	}
	r.rootMount.IncRef()
	return r.rootMount
}

func (r *Runtime) containerMountNamespace(cid string) (*vfs.MountNamespace, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	view, err := r.requireContainerRunningLocked(cid)
	if err != nil {
		return nil, err
	}
	mounts := view.mountNamespace()
	if mounts == nil {
		return nil, fmt.Errorf("boot: 容器 %q 的挂载命名空间已退出", view.ID)
	}
	return mounts, nil
}

func hasNamespaceType(spec *specs.Spec, nsType specs.LinuxNamespaceType) bool {
	if spec == nil || spec.Linux == nil {
		return false
	}
	for _, ns := range spec.Linux.Namespaces {
		if ns.Type == nsType {
			return true
		}
	}
	return false
}

// CreateSubcontainer stages an additional container inside an already-running
// multi-container Runtime, sharing the Sentry's initial network namespace while
// mounting its own rootfs and configuring its PID/UTS/IPC namespaces.
func (r *Runtime) CreateSubcontainer(id string, spec *specs.Spec, sources Sources, opts SubcontainerOptions) error {
	if id == "" || spec == nil || spec.Process == nil || spec.Root == nil || len(spec.Process.Args) == 0 {
		return fmt.Errorf("boot: 子容器 %q 缺少 OCI 配置", id)
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if err := r.requireKernelLocked(); err != nil {
		return err
	}
	if !r.multiContainer {
		return fmt.Errorf("boot: 容器 %q 未启用 multi-container 模式", r.ID)
	}
	if id == r.ID || r.subs[id] != nil {
		return fmt.Errorf("boot: 子容器 %q 已存在", id)
	}
	_, taskCreds, err := containerCredentials(spec, r.UserNS)
	if err != nil {
		return err
	}
	limitSet, err := processLimitsFor(spec)
	if err != nil {
		return err
	}
	subFonts, err := fontsEnabled(spec)
	if err != nil {
		return err
	}
	subCACerts, err := caCertsEnabled(spec)
	if err != nil {
		return err
	}
	ctx := r.Kernel.SupervisorContext()
	pidNS, utsNS, ipcNS, ipcTargetMount, err := r.subcontainerNamespacesLocked(ctx, spec, opts)
	if err != nil {
		return err
	}
	sub := &containerState{
		ID:             id,
		Spec:           spec,
		TaskCreds:      taskCreds,
		limits:         limitSet,
		pidNS:          pidNS,
		utsNS:          utsNS,
		ipcNS:          ipcNS,
		fontsEnabled:   subFonts,
		caCertsEnabled: subCACerts,
	}
	mns, err := r.mountRootFor(id, spec, sources, pidNS, utsNS, ipcNS, ipcTargetMount)
	if err != nil {
		sub.release(ctx)
		return err
	}
	sub.rootMount = mns
	if r.subs == nil {
		r.subs = make(map[string]*containerState)
	}
	r.subs[id] = sub
	r.devices.addUSBMountNamespace(mns)
	r.devices.addPowerSupplyMountNamespace(mns)
	return nil
}

func (r *Runtime) subcontainerNamespacesLocked(
	ctx context.Context,
	spec *specs.Spec,
	opts SubcontainerOptions,
) (*kernel.PIDNamespace, *kernel.UTSNamespace, *kernel.IPCNamespace, *vfs.MountNamespace, error) {
	var pidNS *kernel.PIDNamespace
	if opts.SharePID != "" {
		target, err := r.containerLocked(opts.SharePID)
		if err != nil {
			return nil, nil, nil, nil, fmt.Errorf("boot: 共享 PID 命名空间目标 %q: %w", opts.SharePID, err)
		}
		pidNS = target.pidNS
		pidNS.IncRef()
	} else {
		pidNS = r.Kernel.RootPIDNamespace().NewChild(ctx, r.Kernel, r.UserNS)
	}

	var utsNS *kernel.UTSNamespace
	if hasNamespaceType(spec, specs.UTSNamespace) {
		domainname := spec.Domainname
		if domainname == "" {
			domainname = "(none)"
		}
		utsNS = kernel.NewUTSNamespace(spec.Hostname, domainname, r.UserNS)
		utsNS.SetInode(r.Kernel.GetNamespaceInode(ctx, utsNS).(*nsfs.Inode))
	} else {
		utsNS = r.utsNS
		utsNS.IncRef()
	}

	var ipcNS *kernel.IPCNamespace
	var ipcTargetMount *vfs.MountNamespace
	switch {
	case opts.ShareIPC != "":
		target, err := r.containerLocked(opts.ShareIPC)
		if err != nil {
			utsNS.DecRef(ctx)
			pidNS.DecRef(ctx)
			return nil, nil, nil, nil, fmt.Errorf("boot: 共享 IPC 命名空间目标 %q: %w", opts.ShareIPC, err)
		}
		ipcNS = target.ipcNS
		ipcNS.IncRef()
		ipcTargetMount = target.rootMount
	case hasNamespaceType(spec, specs.IPCNamespace):
		ipcNS = kernel.NewIPCNamespace(r.UserNS)
		if err := ipcNS.InitPosixQueues(ctx, r.Kernel.VFS(), r.RootCreds); err != nil {
			utsNS.DecRef(ctx)
			pidNS.DecRef(ctx)
			return nil, nil, nil, nil, fmt.Errorf("boot: 初始化子容器 IPC 命名空间: %w", err)
		}
		ipcNS.SetInode(r.Kernel.GetNamespaceInode(ctx, ipcNS).(*nsfs.Inode))
	default:
		ipcNS = r.ipcNS
		ipcNS.IncRef()
	}
	return pidNS, utsNS, ipcNS, ipcTargetMount, nil
}

// StartSubcontainer imports stdio, creates the subcontainer's init task inside
// the running Kernel, and starts it.
func (r *Runtime) StartSubcontainer(id string, stdio [3]int) (int32, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if err := r.requireKernelLocked(); err != nil {
		return 0, err
	}
	sub := r.subs[id]
	if sub == nil {
		return 0, fmt.Errorf("boot: 子容器 %q 不存在", id)
	}
	if sub.started {
		return 0, fmt.Errorf("boot: 子容器 %q 已启动", id)
	}
	ctx := r.Kernel.SupervisorContext()
	fdTable, tty, err := r.importStdioFor(id, stdio, sub.TaskCreds, sub.Spec.Process.Terminal, false)
	if err != nil {
		return 0, err
	}
	defer fdTable.DecRef(ctx)
	groups, err := r.initialCgroupsFor(id, sub.Spec)
	if err != nil {
		return 0, err
	}
	process := sub.Spec.Process
	environment, err := r.applyContainerEnv(sub.fontsEnabled, sub.caCertsEnabled, process.Env)
	if err != nil {
		return 0, err
	}
	environment, err = user.MaybeAddExecUserHome(ctx, sub.rootMount, sub.TaskCreds.RealKUID, environment)
	if err != nil {
		return 0, fmt.Errorf("boot: 子容器 %q 的 HOME: %w", id, err)
	}
	cgroupNS := r.Kernel.NewCgroupNamespace(ctx, r.Kernel.Cgroup2FS().RootCgroup(), r.UserNS)
	defer cgroupNS.DecRef(ctx)
	cwd := process.Cwd
	if cwd == "" {
		cwd = "/"
	}
	args := kernel.CreateProcessArgs{
		Argv:             process.Args,
		Envv:             environment,
		WorkingDirectory: cwd,
		Credentials:      sub.TaskCreds,
		FDTable:          fdTable,
		Umask:            processUmask(process),
		Limits:           sub.limits,
		UTSNamespace:     sub.utsNS,
		IPCNamespace:     sub.ipcNS,
		PIDNamespace:     sub.pidNS,
		MountNamespace:   sub.rootMount,
		CgroupNamespace:  cgroupNS,
		InitialCgroups:   groups,
		ContainerID:      id,
		Origin:           kernel.OriginExec,
		TTY:              tty,
	}
	args.Filename, err = user.ResolveExecutablePath(ctx, &args)
	if err != nil {
		return 0, fmt.Errorf("boot: 解析子容器 %q 程序: %w", id, err)
	}
	sub.rootMount.IncRef() // CreateProcess consumes the donated reference, including on error.
	group, _, err := r.Kernel.CreateProcess(args)
	if err != nil {
		return 0, fmt.Errorf("boot: 创建子容器 %q init task: %w", id, err)
	}
	cgroupNS.IncRef()
	sub.cgroupNS = cgroupNS
	sub.cgroup2 = group.Leader().Cgroup2()
	r.Kernel.StartProcess(group)
	sub.initTG = group
	sub.initTTY = tty
	sub.started = true
	return int32(os.Getpid()), nil
}

// WaitContainer blocks until the init process of container id exits.
func (r *Runtime) WaitContainer(id string) (int32, error) {
	if id == "" || id == r.ID {
		return r.Wait()
	}
	r.mu.Lock()
	sub := r.subs[id]
	if sub == nil {
		r.mu.Unlock()
		return 0, fmt.Errorf("boot: 子容器 %q 不存在", id)
	}
	if sub.exited {
		code := sub.exitCode
		r.mu.Unlock()
		return code, nil
	}
	group := sub.initTG
	r.mu.Unlock()
	if group == nil {
		return 0, fmt.Errorf("boot: 子容器 %q 尚未启动", id)
	}
	group.WaitExited()
	code := exitCode(group.ExitStatus())
	r.mu.Lock()
	if cur := r.subs[id]; cur == sub {
		cur.exited, cur.exitCode = true, code
	}
	r.mu.Unlock()
	return code, nil
}

// DestroySubcontainer kills any remaining tasks of subcontainer id, waits for
// them to exit, and releases its mount, PID, UTS, IPC, and cgroup resources.
func (r *Runtime) DestroySubcontainer(id string) error {
	r.mu.Lock()
	if r.closed.Load() {
		r.mu.Unlock()
		return nil
	}
	sub := r.subs[id]
	if sub == nil {
		r.mu.Unlock()
		return nil
	}
	_, finish, err := r.beginKernelIOLocked(stdcontext.Background())
	if err != nil {
		r.mu.Unlock()
		return err
	}
	defer finish()
	delete(r.subs, id)
	wasStarted := sub.started
	paused := r.paused
	if wasStarted {
		r.Kernel.Pause()
		_ = r.Kernel.SendContainerSignal(id, &linux.SignalInfo{Signo: int32(linux.SIGKILL)})
		r.Kernel.Unpause()
	}
	var mns *vfs.MountNamespace
	if r.rootMount != nil {
		mns = r.rootMount
		mns.IncRef()
	}
	r.mu.Unlock()

	// Do not block on WaitExited while the whole container is paused: Pause/Unpause
	// nesting leaves the kernel pause count non-zero so killed tasks cannot run until
	// Resume or Close.
	if wasStarted && !paused {
		for _, t := range r.Kernel.TaskSet().Root.Tasks() {
			if t.ContainerID() == id {
				t.ThreadGroup().WaitExited()
			}
		}
	}
	ctx := r.Kernel.SupervisorContext()
	r.devices.removeUSBMountNamespace(sub.rootMount)
	r.devices.removePowerSupplyMountNamespace(sub.rootMount)
	sub.release(ctx)
	if mns != nil {
		defer mns.DecRef(ctx)
		r.removeContainerCgroups(vfs.WithMountNamespace(ctx, mns), id)
	}
	return nil
}

func (r *Runtime) removeContainerCgroups(ctx context.Context, id string) {
	fs := r.Kernel.VFS()
	for _, ctrl := range kernel.CgroupCtrls {
		controller := r.Kernel.GetCgroupMount(string(ctrl))
		if controller == nil {
			continue
		}
		controllerRoot := vfs.MakeVirtualDentry(controller.Mount, controller.Root)
		pop := &vfs.PathOperation{Root: controllerRoot, Start: controllerRoot, Path: fspath.Parse(id)}
		err := fs.RmdirAt(ctx, r.RootCreds, pop)
		if err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
			// Best-effort cleanup of empty cgroup directories on subcontainer destroy.
			continue
		}
	}
}
