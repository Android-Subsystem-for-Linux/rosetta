//go:build linux || android

package boot

import (
	"fmt"
	"os"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/virtgpu"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/control"
	"gvisor.dev/gvisor/pkg/sentry/control/controlapi"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/host"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/user"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/limits"
	"gvisor.dev/gvisor/runsc/boot/sentryapi"
	"gvisor.dev/gvisor/runsc/specutils"
)

func defaultLimits() (*limits.LimitSet, error) {
	set, err := limits.NewLinuxLimitSet()
	if err != nil {
		return nil, err
	}
	unlimited := limits.Limit{Cur: limits.Infinity, Max: limits.Infinity}
	for _, kind := range []limits.LimitType{
		limits.AS, limits.Core, limits.CPU, limits.Data, limits.FileSize,
		limits.Locks, limits.ProcessCount, limits.Rss, limits.Rttime,
	} {
		set.SetUnchecked(kind, unlimited)
	}
	set.SetUnchecked(limits.MemoryLocked, limits.Limit{Cur: 65536, Max: 65536})
	set.SetUnchecked(limits.MessageQueueBytes, limits.Limit{Cur: 819200, Max: 819200})
	set.SetUnchecked(limits.Nice, limits.Limit{Cur: 0, Max: 0})
	set.SetUnchecked(limits.NumberOfFiles, limits.Limit{Cur: 1048576, Max: 1048576})
	set.SetUnchecked(limits.RealTimePriority, limits.Limit{Cur: 0, Max: 0})
	set.SetUnchecked(limits.SignalsPending, limits.Limit{Cur: 0, Max: 0})
	set.SetUnchecked(limits.Stack, limits.Limit{Cur: 8 << 20, Max: limits.Infinity})
	return set, nil
}

func processLimitsFor(spec *specs.Spec) (*limits.LimitSet, error) {
	set, err := defaultLimits()
	if err != nil {
		return nil, err
	}
	for _, requested := range spec.Process.Rlimits {
		kind, ok := limits.FromLinuxResourceName[requested.Type]
		if !ok || requested.Soft > requested.Hard {
			return nil, fmt.Errorf("boot: OCI rlimit %q 非法", requested.Type)
		}
		set.SetUnchecked(kind, limits.Limit{Cur: requested.Soft, Max: requested.Hard})
	}
	return set, nil
}

func (r *Runtime) processLimits() (*limits.LimitSet, error) {
	return processLimitsFor(r.Spec)
}

// importStdio installs host stdio as guest FDs 0-2. When terminal is true,
// stdio[0] is imported once as a TTY and shared across 0-2 so all three FDs
// refer to the same controlling terminal state. restorable marks the init
// stdio, which the restoring caller replaces under the same keys; exec stdio has
// no caller after restore, so restore kills those processes instead.
func (r *Runtime) importStdio(stdio [3]int, creds *auth.Credentials, terminal, restorable bool) (*kernel.FDTable, *kernel.TTY, error) {
	return r.importStdioFor(r.ID, stdio, creds, terminal, restorable)
}

func (r *Runtime) importStdioFor(id string, stdio [3]int, creds *auth.Credentials, terminal, restorable bool) (*kernel.FDTable, *kernel.TTY, error) {
	ctx := r.Kernel.SupervisorContext()
	table := r.Kernel.NewFDTable()
	if terminal {
		if stdio[0] < 0 {
			table.DecRef(ctx)
			return nil, nil, fmt.Errorf("boot: 终端 stdio 0 描述符缺失")
		}
		owned, err := unix.FcntlInt(uintptr(stdio[0]), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			table.DecRef(ctx)
			return nil, nil, err
		}
		file, err := host.NewFD(ctx, r.Kernel.HostMount(), owned, &host.NewFDOptions{
			IsTTY: true, VirtualOwner: true,
			UID: creds.EffectiveKUID, GID: creds.EffectiveKGID,
			Savable: true, Restorable: restorable, RestoreKey: host.MakeResourceID(id, 0),
		})
		if err != nil {
			_ = unix.Close(owned)
			table.DecRef(ctx)
			return nil, nil, fmt.Errorf("boot: 导入终端 stdio: %w", err)
		}
		for guest := range 3 {
			if _, err := table.NewFDAt(ctx, int32(guest), file, kernel.FDFlags{}); err != nil {
				file.DecRef(ctx)
				table.DecRef(ctx)
				return nil, nil, fmt.Errorf("boot: 安装终端 stdio %d: %w", guest, err)
			}
		}
		tty := file.Impl().(*host.TTYFileDescription).TTY()
		file.DecRef(ctx)
		return table, tty, nil
	}
	for guest, source := range stdio {
		if source < 0 {
			table.DecRef(ctx)
			return nil, nil, fmt.Errorf("boot: stdio %d 描述符缺失", guest)
		}
		owned, err := unix.FcntlInt(uintptr(source), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			table.DecRef(ctx)
			return nil, nil, err
		}
		file, err := host.NewFD(ctx, r.Kernel.HostMount(), owned, &host.NewFDOptions{
			IsTTY: host.IsTTY(owned), VirtualOwner: true,
			UID: creds.EffectiveKUID, GID: creds.EffectiveKGID,
			Savable: true, Restorable: restorable, RestoreKey: host.MakeResourceID(id, guest),
		})
		if err != nil {
			_ = unix.Close(owned)
			table.DecRef(ctx)
			return nil, nil, fmt.Errorf("boot: 导入 stdio %d: %w", guest, err)
		}
		_, err = table.NewFDAt(ctx, int32(guest), file, kernel.FDFlags{})
		file.DecRef(ctx)
		if err != nil {
			table.DecRef(ctx)
			return nil, nil, fmt.Errorf("boot: 安装 stdio %d: %w", guest, err)
		}
	}
	return table, nil, nil
}

func processUmask(process *specs.Process) uint {
	if process.User.Umask != nil {
		return uint(*process.User.Umask)
	}
	return 0o022
}

func (r *Runtime) credentialsFor(process *specs.Process) (*auth.Credentials, error) {
	user := process.User
	kuid := r.UserNS.MapToKUID(auth.UID(user.UID))
	kgid := r.UserNS.MapToKGID(auth.GID(user.GID))
	if !kuid.Ok() || !kgid.Ok() {
		return nil, fmt.Errorf("boot: exec 用户未映射")
	}
	extra := make([]auth.KGID, 0, len(user.AdditionalGids))
	for _, id := range user.AdditionalGids {
		mapped := r.UserNS.MapToKGID(auth.GID(id))
		if !mapped.Ok() {
			return nil, fmt.Errorf("boot: exec 附加组未映射: %d", id)
		}
		extra = append(extra, mapped)
	}
	caps, err := specutils.Capabilities(true, process.Capabilities)
	if err != nil {
		return nil, err
	}
	return auth.NewUserCredentials(kuid, kgid, extra, caps, r.UserNS), nil
}

// Stage 在 Sentry 内准备并挂载 decorfs root/bind，再导入三路 stdio。
func (r *Runtime) Stage(id string, stdio [3]int) error {
	if id == "" || r == nil || r.Kernel == nil {
		return fmt.Errorf("boot: 容器未装配")
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.staged || r.closed.Load() {
		return fmt.Errorf("boot: 容器已经 Stage 或已关闭")
	}
	if len(r.Spec.Process.Args) == 0 || r.Spec.Root.Path == "" {
		return fmt.Errorf("boot: OCI 根或启动命令缺失")
	}
	mns, err := r.mountRoot(id)
	if err != nil {
		return err
	}
	ctx := r.Kernel.SupervisorContext()
	cleanupMount := func() {
		mns.DecRef(ctx)
	}
	limitSet, err := r.processLimits()
	if err != nil {
		cleanupMount()
		return err
	}
	r.ID = id
	table, tty, err := r.importStdio(stdio, r.TaskCreds, r.Spec.Process.Terminal, true)
	if err != nil {
		cleanupMount()
		return err
	}
	r.rootMount = mns
	r.fdTable = table
	r.initTTY = tty
	r.limits = limitSet
	r.staged = true
	return nil
}

// Start 创建 OCI init task 后启动 gVisor Kernel，返回 Service PID。
func (r *Runtime) Start() (int32, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.staged || r.started || r.closed.Load() {
		return 0, fmt.Errorf("boot: 容器未 Stage、已启动或已关闭")
	}
	if r.restored {
		// The restored kernel already contains init and its descendants.
		if err := r.Kernel.Start(); err != nil {
			return 0, fmt.Errorf("boot: 启动恢复的 Kernel: %w", err)
		}
		r.started = true
		return int32(os.Getpid()), nil
	}
	ctx := r.Kernel.SupervisorContext()
	groups, err := r.initialCgroups()
	if err != nil {
		return 0, err
	}
	process := r.Spec.Process
	environment, err := r.applyGraphicsEnv(process.Env)
	if err != nil {
		return 0, err
	}
	environment, err = user.MaybeAddExecUserHome(ctx, r.rootMount, r.TaskCreds.RealKUID, environment)
	if err != nil {
		return 0, fmt.Errorf("boot: init 的 HOME: %w", err)
	}
	cgroupNS := r.Kernel.NewCgroupNamespace(ctx, r.Kernel.Cgroup2FS().RootCgroup(), r.UserNS)
	defer cgroupNS.DecRef(ctx)
	args := kernel.CreateProcessArgs{
		Argv:             process.Args,
		Envv:             environment,
		WorkingDirectory: process.Cwd,
		Credentials:      r.TaskCreds,
		FDTable:          r.fdTable,
		Umask:            processUmask(process),
		Limits:           r.limits,
		UTSNamespace:     r.rootUTSNS(),
		IPCNamespace:     r.rootIPCNS(),
		PIDNamespace:     r.rootPIDNS(),
		MountNamespace:   r.rootMount,
		CgroupNamespace:  cgroupNS,
		InitialCgroups:   groups,
		ContainerID:      r.ID,
		Origin:           kernel.OriginExec,
		TTY:              r.initTTY,
	}
	args.Filename, err = user.ResolveExecutablePath(ctx, &args)
	if err != nil {
		return 0, fmt.Errorf("boot: 解析 init 程序: %w", err)
	}
	r.rootMount.IncRef() // CreateProcess consumes the donated reference, including on error.
	group, _, err := r.Kernel.CreateProcess(args)
	if err != nil {
		return 0, fmt.Errorf("boot: 创建 init task: %w", err)
	}
	// CreateProcess took its own reference; drop the staged one so host stdio
	// (such as a PTY slave) closes as soon as the guest releases its FDs.
	r.fdTable.DecRef(ctx)
	r.fdTable = nil
	if err := r.Kernel.Start(); err != nil {
		return 0, fmt.Errorf("boot: 启动 Kernel: %w", err)
	}
	r.initTG = group
	r.started = true
	return int32(os.Getpid()), nil
}

func exitCode(status linux.WaitStatus) int32 {
	if status.Signaled() {
		return 128 + int32(status.TerminationSignal())
	}
	return int32(status.ExitStatus())
}

// Wait 可在 init 退出后重复调用，得到相同的退出码。
func (r *Runtime) Wait() (int32, error) {
	r.mu.Lock()
	group := r.initTG
	if r.exited {
		code := r.exitCode
		r.mu.Unlock()
		return code, nil
	}
	r.mu.Unlock()
	if group == nil {
		return 0, fmt.Errorf("boot: init 尚未启动")
	}
	group.WaitExited()
	code := exitCode(group.ExitStatus())
	r.mu.Lock()
	r.exited, r.exitCode = true, code
	r.mu.Unlock()
	return code, nil
}

func (r *Runtime) Processes() ([]*controlapi.Process, error) {
	return r.ProcessesFor(r.ID)
}

func (r *Runtime) ProcessesFor(cid string) ([]*controlapi.Process, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	view, err := r.requireContainerRunningLocked(cid)
	if err != nil {
		return nil, err
	}
	var processes []*controlapi.Process
	if err := control.Processes(r.Kernel, view.id, &processes); err != nil {
		return nil, err
	}
	return processes, nil
}

func (r *Runtime) MemoryUsage(full bool) (controlapi.MemoryUsage, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if err := r.requireKernelLocked(); err != nil {
		return controlapi.MemoryUsage{}, err
	}
	return r.collectMemoryUsageLocked(full)
}

func (r *Runtime) collectMemoryUsageLocked(full bool) (controlapi.MemoryUsage, error) {
	var snapshot controlapi.MemoryUsage
	usage := control.Usage{Kernel: r.Kernel}
	if err := usage.Collect(&controlapi.MemoryUsageOpts{Full: full}, &snapshot); err != nil {
		return snapshot, fmt.Errorf("boot: 采集容器 %q 的内存用量: %w", r.ID, err)
	}
	return snapshot, nil
}

func (r *Runtime) Stats() (sentryapi.Stats, error) {
	return r.StatsFor(r.ID)
}

func (r *Runtime) StatsFor(cid string) (sentryapi.Stats, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	view, err := r.requireContainerRunningLocked(cid)
	if err != nil {
		return sentryapi.Stats{}, err
	}
	memory, err := r.collectMemoryUsageLocked(false)
	if err != nil {
		return sentryapi.Stats{}, err
	}
	var stats sentryapi.Stats
	stats.Memory.Usage.Usage = memory.Total
	stats.CPU.Usage.Total = control.ContainerUsage(r.Kernel)[view.id]
	stats.Pids.Current = uint64(r.Kernel.RootPIDNamespace().NumTasksPerContainer(view.id))
	network := r.Kernel.RootNetworkNamespace().Stack()
	for _, nic := range network.Interfaces() {
		// StatDev holds the columns of /proc/net/dev: RX starts at 0, TX at 8.
		var counters inet.StatDev
		if err := network.Statistics(&counters, nic.Name); err != nil {
			return sentryapi.Stats{}, fmt.Errorf("boot: 容器 %q 采集网卡 %q: %w", view.id, nic.Name, err)
		}
		stats.NetworkInterfaces = append(stats.NetworkInterfaces, &sentryapi.NetworkInterface{
			Name:    nic.Name,
			RxBytes: counters[0], RxPackets: counters[1],
			TxBytes: counters[8], TxPackets: counters[9],
		})
	}
	return stats, nil
}

func (r *Runtime) Signal(signo int32, all bool) error {
	return r.SignalFor(r.ID, signo, all)
}

func (r *Runtime) SignalFor(cid string, signo int32, all bool) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() {
		return fmt.Errorf("boot: 容器 %q 已关闭", cid)
	}
	view, err := r.containerLocked(cid)
	if err != nil {
		return err
	}
	if view.initTG == nil {
		return fmt.Errorf("boot: init 尚未启动")
	}
	info := &linux.SignalInfo{Signo: signo}
	if !all {
		return r.Kernel.SendExternalSignalThreadGroup(view.initTG, info)
	}
	r.Kernel.Pause()
	defer r.Kernel.Unpause()
	return r.Kernel.SendContainerSignal(view.id, info)
}

func (r *Runtime) SignalForeground(signo int32) error {
	return r.SignalForegroundFor(r.ID, signo)
}

func (r *Runtime) SignalForegroundFor(cid string, signo int32) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() {
		return fmt.Errorf("boot: 容器 %q 已关闭", cid)
	}
	view, err := r.containerLocked(cid)
	if err != nil {
		return err
	}
	if view.initTG == nil {
		return fmt.Errorf("boot: init 尚未启动")
	}
	return r.signalTTYLocked(view.initTG, view.initTTY, signo)
}

func (r *Runtime) signalTTYLocked(group *kernel.ThreadGroup, tty *kernel.TTY, signo int32) error {
	info := &linux.SignalInfo{Signo: signo}
	if tty != nil {
		if ttyTG := tty.ThreadGroup(); ttyTG != nil {
			if pg, _ := ttyTG.ForegroundProcessGroup(tty); pg != nil {
				return r.Kernel.SendExternalSignalProcessGroup(pg, info)
			}
		}
	}
	return r.Kernel.SendExternalSignalThreadGroup(group, info)
}

// ExecStart 在同一个 Kernel 和 mount namespace 中创建第二个 OCI 进程,
// 返回句柄;退出等待与定向信号都经句柄完成。
func (r *Runtime) ExecStart(process *specs.Process, stdio [3]int) (*ExecHandle, error) {
	return r.ExecStartFor(r.ID, process, stdio)
}

func (r *Runtime) ExecStartFor(cid string, process *specs.Process, stdio [3]int) (*ExecHandle, error) {
	if process == nil || len(process.Args) == 0 {
		return nil, fmt.Errorf("boot: exec 缺启动命令")
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	view, err := r.requireContainerRunningLocked(cid)
	if err != nil {
		return nil, err
	}
	credentials, err := r.credentialsFor(process)
	if err != nil {
		return nil, err
	}
	fdTable, tty, err := r.importStdioFor(view.id, stdio, credentials, process.Terminal, false)
	if err != nil {
		return nil, err
	}
	ctx := r.Kernel.SupervisorContext()
	defer fdTable.DecRef(ctx)
	initial := view.spec.Process
	workingDirectory := process.Cwd
	if workingDirectory == "" {
		workingDirectory = initial.Cwd
	}
	environment := process.Env
	if environment == nil {
		environment = initial.Env
	}
	environment, err = r.applyGraphicsEnv(environment)
	if err != nil {
		return nil, err
	}
	if environment, err = user.MaybeAddExecUserHome(ctx, view.rootMount, credentials.RealKUID, environment); err != nil {
		return nil, fmt.Errorf("boot: exec 的 HOME: %w", err)
	}
	groups, err := r.initialCgroupsFor(view.id, view.spec)
	if err != nil {
		return nil, err
	}
	cgroupNS := view.initTG.Leader().GetCgroupNamespace()
	defer cgroupNS.DecRef(ctx)
	args := kernel.CreateProcessArgs{
		Argv:             process.Args,
		Envv:             environment,
		WorkingDirectory: workingDirectory,
		Credentials:      credentials,
		FDTable:          fdTable,
		Umask:            processUmask(process),
		Limits:           view.limits,
		UTSNamespace:     view.utsNS,
		IPCNamespace:     view.ipcNS,
		PIDNamespace:     view.pidNS,
		MountNamespace:   view.rootMount,
		CgroupNamespace:  cgroupNS,
		InitialCgroups:   groups,
		ContainerID:      view.id,
		Origin:           kernel.OriginExec,
		TTY:              tty,
	}
	args.Filename, err = user.ResolveExecutablePath(ctx, &args)
	if err != nil {
		return nil, fmt.Errorf("boot: 解析 exec 程序: %w", err)
	}
	view.rootMount.IncRef() // CreateProcess consumes this reference, including on error.
	group, _, err := r.Kernel.CreateProcess(args)
	if err != nil {
		return nil, fmt.Errorf("boot: 创建 exec task: %w", err)
	}
	// CreateProcess 只建立 task;运行中的 Kernel 不会自动启动新 task。
	// 与关闭共用 r.mu,保证 Close 不会在创建与启动之间释放内核。
	r.Kernel.StartProcess(group)
	return &ExecHandle{runtime: r, group: group, tty: tty}, nil
}

// ExecHandle 是一个 exec 进程的句柄:等待退出与定向信号都经它。
type ExecHandle struct {
	runtime *Runtime
	group   *kernel.ThreadGroup
	tty     *kernel.TTY
}

// Wait 阻塞至进程退出并返回退出码。
func (h *ExecHandle) Wait() (int32, error) {
	h.group.WaitExited()
	return exitCode(h.group.ExitStatus()), nil
}

// Signal 向该 exec 进程组投递外部信号;进程已退出时由内核返回错误。
func (h *ExecHandle) Signal(signo int32) error {
	h.runtime.mu.Lock()
	defer h.runtime.mu.Unlock()
	if h.runtime.closed.Load() {
		return fmt.Errorf("boot: exec 所属内核已关闭")
	}
	return h.runtime.Kernel.SendExternalSignalThreadGroup(h.group, &linux.SignalInfo{Signo: signo})
}

// SignalForeground 向该 exec 会话的终端前台进程组投递信号。
func (h *ExecHandle) SignalForeground(signo int32) error {
	h.runtime.mu.Lock()
	defer h.runtime.mu.Unlock()
	if h.runtime.closed.Load() {
		return fmt.Errorf("boot: exec 所属内核已关闭")
	}
	return h.runtime.signalTTYLocked(h.group, h.tty, signo)
}

func (r *Runtime) Pause() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.started || r.paused || r.closed.Load() {
		return fmt.Errorf("boot: 容器状态不允许暂停")
	}
	r.Kernel.Pause()
	r.paused = true
	return nil
}

const (
	guestVulkanDriverFilesEnv = "VK_DRIVER_FILES=" + assets.OptMountPath + "/graphics/share/vulkan/icd.d/asl_icd.aarch64.json"
	guestGraphicsLibDir       = assets.OptMountPath + "/graphics/lib"
	guestGraphicsZinkLibDir   = guestGraphicsLibDir + "/zink"
	guestLibvaDriverNameEnv   = "LIBVA_DRIVER_NAME=asl"
	guestLibvaDriversPathEnv  = "LIBVA_DRIVERS_PATH=" + guestGraphicsLibDir + "/dri"
)

func (r *Runtime) hostGraphicsCaps() virtgpu.HostCaps {
	if !r.virtgpuEnabled {
		return virtgpu.HostCaps{}
	}
	return r.graphicsCaps
}

// applyGraphicsEnv injects VK_DRIVER_FILES, Zink/MobileGlues LD_LIBRARY_PATH
// routing, and VA-API driver selection on container init and exec.
func (r *Runtime) applyGraphicsEnv(env []string) ([]string, error) {
	if !r.virtgpuEnabled {
		return env, nil
	}
	caps := r.hostGraphicsCaps()
	backend := envValue(env, "ASL_GL_BACKEND")
	var useZink bool
	switch backend {
	case "":
		useZink = caps.HasZink
	case "zink":
		useZink = true
	case "mobileglues":
		useZink = false
	default:
		return nil, fmt.Errorf("boot: invalid ASL_GL_BACKEND=%q (expected \"zink\" or \"mobileglues\")", backend)
	}

	out := make([]string, len(env))
	copy(out, env)

	if caps.HasVulkan && !hasEnvVar(out, "VK_DRIVER_FILES") {
		out = append(out, guestVulkanDriverFilesEnv)
	}
	if caps.HasVideoDecode {
		if !hasEnvVar(out, "LIBVA_DRIVER_NAME") {
			out = append(out, guestLibvaDriverNameEnv)
		}
		if !hasEnvVar(out, "LIBVA_DRIVERS_PATH") {
			out = append(out, guestLibvaDriversPathEnv)
		}
	}
	if useZink {
		out = upsertEnvPath(out, "LD_LIBRARY_PATH", []string{guestGraphicsZinkLibDir}, []string{guestGraphicsLibDir}, "")
	} else if backend == "mobileglues" {
		out = upsertEnvPath(out, "LD_LIBRARY_PATH", nil, []string{guestGraphicsLibDir}, guestGraphicsZinkLibDir)
	}
	return out, nil
}

func hasEnvVar(env []string, key string) bool {
	prefix := key + "="
	for _, entry := range env {
		if strings.HasPrefix(entry, prefix) {
			return true
		}
	}
	return false
}

func envValue(env []string, key string) string {
	prefix := key + "="
	for i := len(env) - 1; i >= 0; i-- {
		if strings.HasPrefix(env[i], prefix) {
			return strings.TrimPrefix(env[i], prefix)
		}
	}
	return ""
}

func upsertEnvPath(env []string, key string, prepend, appendDirs []string, stripDir string) []string {
	prefix := key + "="
	idx := -1
	var existing []string
	for i, entry := range env {
		if strings.HasPrefix(entry, prefix) {
			idx = i
			raw := strings.TrimPrefix(entry, prefix)
			if raw != "" {
				for _, part := range strings.Split(raw, ":") {
					if part != "" && part != stripDir {
						existing = append(existing, part)
					}
				}
			}
			break
		}
	}
	if idx == -1 && len(prepend) == 0 && len(appendDirs) == 0 {
		return env
	}
	seen := make(map[string]struct{}, len(prepend)+len(existing)+len(appendDirs))
	merged := make([]string, 0, len(prepend)+len(existing)+len(appendDirs))
	addUnique := func(dirs []string) {
		for _, d := range dirs {
			if d == "" || d == stripDir {
				continue
			}
			if _, ok := seen[d]; ok {
				continue
			}
			seen[d] = struct{}{}
			merged = append(merged, d)
		}
	}
	addUnique(prepend)
	addUnique(existing)
	addUnique(appendDirs)
	val := prefix + strings.Join(merged, ":")
	if idx >= 0 {
		env[idx] = val
		return env
	}
	return append(env, val)
}

func (r *Runtime) Resume() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.paused || r.closed.Load() {
		return fmt.Errorf("boot: 容器状态不允许恢复")
	}
	r.Kernel.Unpause()
	r.paused = false
	return nil
}
