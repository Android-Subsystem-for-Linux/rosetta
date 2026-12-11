//go:build linux || android

package boot

import (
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

type subcontainer struct {
	id        string
	spec      *specs.Spec
	creds     *auth.Credentials
	limits    *limits.LimitSet
	rootMount *vfs.MountNamespace
	pidNS     *kernel.PIDNamespace
	utsNS     *kernel.UTSNamespace
	ipcNS     *kernel.IPCNamespace
	initTG    *kernel.ThreadGroup
	initTTY   *kernel.TTY
	started   bool
	exited    bool
	exitCode  int32
}

func (s *subcontainer) release(ctx context.Context) {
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
}

type containerView struct {
	id        string
	spec      *specs.Spec
	rootMount *vfs.MountNamespace
	limits    *limits.LimitSet
	pidNS     *kernel.PIDNamespace
	utsNS     *kernel.UTSNamespace
	ipcNS     *kernel.IPCNamespace
	initTG    *kernel.ThreadGroup
	initTTY   *kernel.TTY
	started   bool
	exited    bool
}

func (r *Runtime) rootPIDNS() *kernel.PIDNamespace {
	if r.pidNS != nil {
		return r.pidNS
	}
	if r.Kernel == nil {
		return nil
	}
	return r.Kernel.RootPIDNamespace()
}

func (r *Runtime) rootUTSNS() *kernel.UTSNamespace {
	if r.utsNS != nil {
		return r.utsNS
	}
	if r.Kernel == nil {
		return nil
	}
	return r.Kernel.RootUTSNamespace()
}

func (r *Runtime) rootIPCNS() *kernel.IPCNamespace {
	if r.ipcNS != nil {
		return r.ipcNS
	}
	if r.Kernel == nil {
		return nil
	}
	return r.Kernel.RootIPCNamespace()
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

func (r *Runtime) containerLocked(cid string) (containerView, error) {
	if cid == "" || cid == r.ID {
		return containerView{
			id:        r.ID,
			spec:      r.Spec,
			rootMount: r.rootMount,
			limits:    r.limits,
			pidNS:     r.rootPIDNS(),
			utsNS:     r.rootUTSNS(),
			ipcNS:     r.rootIPCNS(),
			initTG:    r.initTG,
			initTTY:   r.initTTY,
			started:   r.started,
			exited:    r.exited,
		}, nil
	}
	sub := r.subs[cid]
	if sub == nil {
		return containerView{}, fmt.Errorf("boot: 容器 %q 不存在", cid)
	}
	return containerView{
		id:        sub.id,
		spec:      sub.spec,
		rootMount: sub.rootMount,
		limits:    sub.limits,
		pidNS:     sub.pidNS,
		utsNS:     sub.utsNS,
		ipcNS:     sub.ipcNS,
		initTG:    sub.initTG,
		initTTY:   sub.initTTY,
		started:   sub.started,
		exited:    sub.exited,
	}, nil
}

func (r *Runtime) requireContainerRunningLocked(cid string) (containerView, error) {
	if err := r.requireKernelLocked(); err != nil {
		return containerView{}, err
	}
	view, err := r.containerLocked(cid)
	if err != nil {
		return containerView{}, err
	}
	if !view.started || view.exited {
		return containerView{}, fmt.Errorf("boot: 容器 %q 未运行", view.id)
	}
	return view, nil
}

func (r *Runtime) containerMountNamespace(cid string) (*vfs.MountNamespace, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	view, err := r.requireContainerRunningLocked(cid)
	if err != nil {
		return nil, err
	}
	mounts := view.initTG.Leader().GetMountNamespace()
	if mounts == nil {
		return nil, fmt.Errorf("boot: 容器 %q 的挂载命名空间已退出", view.id)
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
	ctx := r.Kernel.SupervisorContext()
	pidNS, utsNS, ipcNS, err := r.subcontainerNamespacesLocked(ctx, spec, opts)
	if err != nil {
		return err
	}
	sub := &subcontainer{
		id:     id,
		spec:   spec,
		creds:  taskCreds,
		limits: limitSet,
		pidNS:  pidNS,
		utsNS:  utsNS,
		ipcNS:  ipcNS,
	}
	mns, err := r.mountRootFor(id, spec, sources, pidNS, utsNS, ipcNS)
	if err != nil {
		sub.release(ctx)
		return err
	}
	sub.rootMount = mns
	if r.subs == nil {
		r.subs = make(map[string]*subcontainer)
	}
	r.subs[id] = sub
	return nil
}

func (r *Runtime) subcontainerNamespacesLocked(
	ctx context.Context,
	spec *specs.Spec,
	opts SubcontainerOptions,
) (*kernel.PIDNamespace, *kernel.UTSNamespace, *kernel.IPCNamespace, error) {
	var pidNS *kernel.PIDNamespace
	if opts.SharePID != "" {
		target, err := r.containerLocked(opts.SharePID)
		if err != nil {
			return nil, nil, nil, fmt.Errorf("boot: 共享 PID 命名空间目标 %q: %w", opts.SharePID, err)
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
		utsNS = r.rootUTSNS()
		utsNS.IncRef()
	}

	var ipcNS *kernel.IPCNamespace
	switch {
	case opts.ShareIPC != "":
		target, err := r.containerLocked(opts.ShareIPC)
		if err != nil {
			utsNS.DecRef(ctx)
			pidNS.DecRef(ctx)
			return nil, nil, nil, fmt.Errorf("boot: 共享 IPC 命名空间目标 %q: %w", opts.ShareIPC, err)
		}
		ipcNS = target.ipcNS
		ipcNS.IncRef()
	case hasNamespaceType(spec, specs.IPCNamespace):
		ipcNS = kernel.NewIPCNamespace(r.UserNS)
		if err := ipcNS.InitPosixQueues(ctx, r.Kernel.VFS(), r.RootCreds); err != nil {
			utsNS.DecRef(ctx)
			pidNS.DecRef(ctx)
			return nil, nil, nil, fmt.Errorf("boot: 初始化子容器 IPC 命名空间: %w", err)
		}
		ipcNS.SetInode(r.Kernel.GetNamespaceInode(ctx, ipcNS).(*nsfs.Inode))
	default:
		ipcNS = r.rootIPCNS()
		ipcNS.IncRef()
	}
	return pidNS, utsNS, ipcNS, nil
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
	fdTable, tty, err := r.importStdioFor(id, stdio, sub.creds, sub.spec.Process.Terminal, false)
	if err != nil {
		return 0, err
	}
	defer fdTable.DecRef(ctx)
	groups, err := r.initialCgroupsFor(id, sub.spec)
	if err != nil {
		return 0, err
	}
	process := sub.spec.Process
	environment, err := user.MaybeAddExecUserHome(ctx, sub.rootMount, sub.creds.RealKUID, process.Env)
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
		Credentials:      sub.creds,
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
	delete(r.subs, id)
	wasStarted := sub.started
	if wasStarted {
		r.Kernel.Pause()
		_ = r.Kernel.SendContainerSignal(id, &linux.SignalInfo{Signo: int32(linux.SIGKILL)})
		r.Kernel.Unpause()
	}
	r.mu.Unlock()

	if wasStarted {
		for _, t := range r.Kernel.TaskSet().Root.Tasks() {
			if t.ContainerID() == id {
				t.ThreadGroup().WaitExited()
			}
		}
	}
	ctx := r.Kernel.SupervisorContext()
	sub.release(ctx)
	r.mu.Lock()
	var mns *vfs.MountNamespace
	if !r.closed.Load() && r.rootMount != nil {
		mns = r.rootMount
		mns.IncRef()
	}
	r.mu.Unlock()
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
		err := fs.RmdirAt(ctx, r.SetupCreds, pop)
		if err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
			// Best-effort cleanup of empty cgroup directories on subcontainer destroy.
			continue
		}
	}
}
