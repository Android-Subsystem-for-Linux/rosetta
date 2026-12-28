//go:build linux || android

// Package boot 在sentry 进程 中装配单个 gVisor 内核。
package boot

import (
	stdcontext "context"
	"fmt"
	"os"
	"runtime"
	"slices"
	"strconv"
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/usb"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/hostfonts"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/hostos"
	"gvisor.dev/gvisor/pkg/memutil"
	"gvisor.dev/gvisor/pkg/metric"
	"gvisor.dev/gvisor/pkg/rand"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/kernel/version"
	"gvisor.dev/gvisor/pkg/sentry/loader"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	sentrytime "gvisor.dev/gvisor/pkg/sentry/time"
	"gvisor.dev/gvisor/pkg/sentry/usage"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/runsc/specutils"

	_ "gvisor.dev/gvisor/pkg/sentry/socket/hostinet"
	_ "gvisor.dev/gvisor/pkg/sentry/socket/netlink"
	_ "gvisor.dev/gvisor/pkg/sentry/socket/netlink/route"
	_ "gvisor.dev/gvisor/pkg/sentry/socket/netlink/uevent"
	_ "gvisor.dev/gvisor/pkg/sentry/socket/unix"
	_ "gvisor.dev/gvisor/pkg/sentry/syscalls/linux"
)

// kernelRelease is the Linux uname(2) release string advertised by ASL Sentry.
const kernelRelease = "4.19.0-gvisor-standard-ASL"

// MultiContainerAnnotation enables isolated per-container child PID namespaces
// with ReserveInitTID on the root PID namespace, so subcontainers can join this
// Sentry and survive the root container's exit.
const MultiContainerAnnotation = "dev.asl.sandbox.multi-container"

// Singleton role keys passed to RuntimeOptions.EnsureSingleton.
const (
	SingletonCodecRole     = "codec"
	SingletonCameraRole    = "camera"
	SingletonBluetoothRole = "bluetooth"
	SingletonInferenceRole = "inference"
)

// RuntimeOptions configures optional host callbacks for a Sentry Runtime.
type RuntimeOptions struct {
	// EnsureSingleton wakes or restarts an on-demand host singleton Role
	// (such as SingletonCodecRole, SingletonCameraRole, or
	// SingletonBluetoothRole) when dialing its Unix socket fails with ENOENT
	// or ECONNREFUSED.
	EnsureSingleton func(ctx stdcontext.Context, roleKey string) error
	// HostFontImages lists read-only host EROFS font images contributed by the
	// embedding app via HostFontImage SPI, mounted under /mnt/asl/opt/fonts/host/<id>.
	HostFontImages []HostFontImage
	// HostSystemFonts overrides NDK system font discovery when HostSystemFontsSet is true.
	HostSystemFonts    []hostfonts.FontEntry
	HostSystemFontsSet bool
	// CACertsPEM carries the synthesized host PEM CA root bundle projected
	// read-only at /mnt/asl/run/ssl/ca-certificates.crt when dev.asl.ca-certs=true.
	CACertsPEM []byte
	// USBHost provides in-process Android UsbManager open/lease callbacks when
	// dev.asl.usb=true.
	USBHost usb.Host
	// InitialUSBDevices seeds the container USB Hub with devices attached before
	// guest init starts.
	InitialUSBDevices []usb.DeviceSnapshot
}

var initGlobal struct {
	once sync.Once
	err  error
}

func initProcessGlobals() error {
	initGlobal.once.Do(func() {
		if err := version.SetRelease(kernelRelease); err != nil {
			initGlobal.err = fmt.Errorf("boot: 内核版本: %w", err)
			return
		}
		if err := rand.Init(); err != nil {
			initGlobal.err = fmt.Errorf("boot: 随机源: %w", err)
			return
		}
		if err := usage.Init(); err != nil {
			initGlobal.err = fmt.Errorf("boot: 内存记账: %w", err)
			return
		}
		if err := metric.Initialize(); err != nil {
			initGlobal.err = fmt.Errorf("boot: 指标注册: %w", err)
		}
	})
	return initGlobal.err
}

// configureTotalMemory mirrors runsc's boot memory setup: /proc/meminfo,
// sysinfo(2), and tmpfs default limits derive total RAM from host RAM capped
// by the container's OCI memory limit when set.
func configureTotalMemory(spec *specs.Spec) error {
	totalHostMem, err := hostos.TotalSystemMemory()
	if err != nil {
		return fmt.Errorf("boot: 宿主机总内存: %w", err)
	}
	totalMem := totalHostMem
	if spec.Linux != nil && spec.Linux.Resources != nil && spec.Linux.Resources.Memory != nil &&
		spec.Linux.Resources.Memory.Limit != nil && *spec.Linux.Resources.Memory.Limit > 0 {
		if limit := uint64(*spec.Linux.Resources.Memory.Limit); limit < totalMem {
			totalMem = limit
		}
	}
	usage.MinimumTotalMemoryBytes = totalMem
	usage.MaximumTotalMemoryBytes = totalMem
	return nil
}

type Runtime struct {
	containerState
	Kernel             *kernel.Kernel
	RootCreds          *auth.Credentials
	UserNS             *auth.UserNamespace
	multiContainer     bool
	devices            kernelDeviceSet
	closed             atomic.Bool
	closeMu            sync.Mutex
	mu                 sync.Mutex
	staged             bool
	restored           bool
	paused             bool
	checkpointing      bool
	subs               map[string]*containerState // protected by mu
	kernelIO           kernelIO
	blockProfile       sync.Mutex
	mutexProfile       sync.Mutex
	fdTable            *kernel.FDTable
	sources            Sources
	resources          assets.Resources
	dataDir            string
	erofsMounts        map[string]*vfs.Mount // protected by mu
	coreSubmounts      map[string]*vfs.Mount // restored core.erofs sub-mounts, protected by mu
	restoredImages     []string              // checkpoint EROFS image names, protected by mu
	hostFontImages     []HostFontImage
	hostSystemFonts    []hostfonts.FontEntry
	hostSystemFontsSet bool
	fontsSystemChecked bool       // protected by mu
	fontsMount         *vfs.Mount // protected by mu
	fontsEverMounted   bool       // protected by mu
	caCertsPEM         []byte     // protected by mu
	decorfs            *decorfs.FilesystemType
	gateway            *gateway.Gateway
	localDNS           *gateway.LocalDNS
	hostBinder         *gateway.HostSocketBinder
	links              map[string]hostLink               // protected by mu
	redirects          map[redirectKey]*gateway.Redirect // protected by mu
}

func newMemoryFile() (*pgalloc.MemoryFile, error) {
	fd, err := memutil.CreateMemFD("asl-sentry-memory", 0)
	if err != nil {
		return nil, err
	}
	file := os.NewFile(uintptr(fd), "asl-sentry-memory")
	memory, err := pgalloc.NewMemoryFile(file, pgalloc.MemoryFileOpts{
		DelayedEviction: pgalloc.DelayedEvictionManual,
	})
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	return memory, nil
}

// containerCredentials derives the OCI process credentials inside userNS: a
// new root namespace when booting, or the restored kernel's root namespace.
func containerCredentials(spec *specs.Spec, userNS *auth.UserNamespace) (root, task *auth.Credentials, err error) {
	if spec.Linux != nil {
		if len(spec.Linux.UIDMappings) != 0 || len(spec.Linux.GIDMappings) != 0 {
			return nil, nil, fmt.Errorf("boot: Android 不支持 OCI 宿主 UID/GID 映射")
		}
		for _, ns := range spec.Linux.Namespaces {
			if ns.Type == specs.UserNamespace {
				return nil, nil, fmt.Errorf("boot: Android 不支持 OCI 宿主 user namespace")
			}
		}
	}
	task, err = processCredentials(spec.Process, userNS)
	if err != nil {
		return nil, nil, err
	}
	return auth.NewRootCredentials(userNS), task, nil
}

func processCredentials(process *specs.Process, userNS *auth.UserNamespace) (*auth.Credentials, error) {
	user := process.User
	kuid := userNS.MapToKUID(auth.UID(user.UID))
	kgid := userNS.MapToKGID(auth.GID(user.GID))
	if !kuid.Ok() || !kgid.Ok() {
		return nil, fmt.Errorf("boot: OCI UID/GID 无效")
	}
	extra := make([]auth.KGID, 0, len(user.AdditionalGids))
	for _, id := range user.AdditionalGids {
		mapped := userNS.MapToKGID(auth.GID(id))
		if !mapped.Ok() {
			return nil, fmt.Errorf("boot: OCI 附加组无效: %d", id)
		}
		extra = append(extra, mapped)
	}
	caps, err := specutils.Capabilities(true, process.Capabilities)
	if err != nil {
		return nil, fmt.Errorf("boot: OCI 能力: %w", err)
	}
	return auth.NewUserCredentials(kuid, kgid, extra, caps, userNS), nil
}

// kernelOptions are the OCI annotations that configure kernel objects.
type kernelOptions struct {
	allowPacketWrite bool
	allowSUID        bool
	multiContainer   bool
	fontsEnabled     bool
	caCertsEnabled   bool
	virtgpuSocket    string
	codecSocket      string
	cameraSocket     string
	tpmSocket        string
	bluetoothSocket  string
	inferenceSocket  string
	usbEnabled       bool
	network          networkConfig
}

func parseKernelOptions(spec *specs.Spec) (kernelOptions, error) {
	opts := kernelOptions{network: networkConfig{loopbackUp: true, mode: gateway.NetworkSandbox}}
	var err error
	if raw, ok := spec.Annotations["dev.gvisor.flag.allow-packet-socket-write"]; ok {
		if opts.allowPacketWrite, err = strconv.ParseBool(raw); err != nil {
			return opts, fmt.Errorf("boot: allow-packet-socket-write annotation: %w", err)
		}
	}
	if raw, ok := spec.Annotations[gateway.NetworkAnnotation]; ok {
		if opts.network.mode, err = gateway.ParseNetwork(raw); err != nil {
			return opts, fmt.Errorf("boot: %s annotation: %w", gateway.NetworkAnnotation, err)
		}
	}
	if raw, ok := spec.Annotations[gateway.PortsAnnotation]; ok {
		if opts.network.mode != gateway.NetworkSandbox {
			return opts, fmt.Errorf("boot: %s 需要 sandbox 网络", gateway.PortsAnnotation)
		}
		if opts.network.ports, err = gateway.ParsePorts(raw); err != nil {
			return opts, fmt.Errorf("boot: %s annotation: %w", gateway.PortsAnnotation, err)
		}
	}
	if raw, ok := spec.Annotations[gateway.NetworkBindAnnotation]; ok {
		if _, err = gateway.ParseNetworkBind(raw); err != nil {
			return opts, fmt.Errorf("boot: %s annotation: %w", gateway.NetworkBindAnnotation, err)
		}
	}
	if raw, ok := spec.Annotations["dev.asl.network.extra-nics"]; ok {
		opts.network.extraNICs, err = strconv.Atoi(raw)
		if err != nil || opts.network.extraNICs < 0 {
			return opts, fmt.Errorf("boot: extra-nics annotation must be a nonnegative integer: %q", raw)
		}
		// 额外网卡从 eth0 起编号，与网关的 eth0 同名，也不适用于 host 模式。
		if opts.network.extraNICs > 0 && opts.network.mode != gateway.NetworkNone {
			return opts, fmt.Errorf("boot: extra-nics 需要 none 网络")
		}
	}
	if raw, ok := spec.Annotations["dev.gvisor.flag.allow-suid"]; ok {
		if opts.allowSUID, err = strconv.ParseBool(raw); err != nil {
			return opts, fmt.Errorf("boot: allow-suid annotation: %w", err)
		}
	}
	if raw, ok := spec.Annotations["dev.asl.allow-suid"]; ok {
		if opts.allowSUID, err = strconv.ParseBool(raw); err != nil {
			return opts, fmt.Errorf("boot: dev.asl.allow-suid annotation: %w", err)
		}
	}
	if raw, ok := spec.Annotations[MultiContainerAnnotation]; ok {
		if opts.multiContainer, err = strconv.ParseBool(raw); err != nil {
			return opts, fmt.Errorf("boot: %s annotation: %w", MultiContainerAnnotation, err)
		}
	}
	if raw, ok := spec.Annotations["dev.asl.virtgpu.socket"]; ok {
		opts.virtgpuSocket = raw
	}
	if raw, ok := spec.Annotations["dev.asl.codec.socket"]; ok {
		opts.codecSocket = raw
	}
	if raw, ok := spec.Annotations["dev.asl.camera.socket"]; ok {
		opts.cameraSocket = raw
	}
	if raw, ok := spec.Annotations["dev.asl.tpm.socket"]; ok {
		opts.tpmSocket = raw
	}
	if raw, ok := spec.Annotations["dev.asl.bluetooth.socket"]; ok {
		opts.bluetoothSocket = raw
	}
	if raw, ok := spec.Annotations["dev.asl.inference.socket"]; ok {
		opts.inferenceSocket = raw
	}
	if opts.usbEnabled, err = usbEnabled(spec); err != nil {
		return opts, err
	}
	if opts.fontsEnabled, err = fontsEnabled(spec); err != nil {
		return opts, err
	}
	if opts.caCertsEnabled, err = caCertsEnabled(spec); err != nil {
		return opts, err
	}
	return opts, nil
}

// New 只装配内核对象；Stage 与 Start 使用同一 Runtime 完成 OCI 生命周期。
func New(plat platform.Platform, spec *specs.Spec, numCPU int, memory *pgalloc.MemoryFile, resources assets.Resources, dataDir string, sources Sources) (*Runtime, error) {
	return NewWithOptions(plat, spec, numCPU, memory, resources, dataDir, sources, RuntimeOptions{})
}

// NewWithOptions is like New with optional host callbacks such as singleton
// Role self-healing.
func NewWithOptions(plat platform.Platform, spec *specs.Spec, numCPU int, memory *pgalloc.MemoryFile, resources assets.Resources, dataDir string, sources Sources, runtimeOpts RuntimeOptions) (result *Runtime, resultErr error) {
	defer func() {
		if resultErr != nil && memory != nil {
			memory.Destroy()
		}
	}()
	if resources == nil || plat == nil || spec == nil || spec.Process == nil || spec.Root == nil {
		return nil, fmt.Errorf("boot: 缺少平台或 OCI 配置")
	}
	if err := initProcessGlobals(); err != nil {
		return nil, err
	}
	if err := configureTotalMemory(spec); err != nil {
		return nil, err
	}
	if numCPU <= 0 {
		numCPU = runtime.NumCPU()
	}
	opts, err := parseKernelOptions(spec)
	if err != nil {
		return nil, err
	}
	hostFontImages, err := validateHostFontImages(runtimeOpts.HostFontImages)
	if err != nil {
		return nil, err
	}
	caCertsPEM, err := cloneValidatedCACertsPEM(opts.caCertsEnabled, runtimeOpts.CACertsPEM)
	if err != nil {
		return nil, err
	}
	userNS := auth.NewRootUserNamespace()
	rootCreds, taskCreds, err := containerCredentials(spec, userNS)
	if err != nil {
		return nil, err
	}
	stack, err := opts.network.newRootNamespace(userNS, opts.allowPacketWrite)
	if err != nil {
		return nil, fmt.Errorf("boot: 网络命名空间: %w", err)
	}
	// 创建 Runtime 之前失败时在这里关闭网关或本地 DNS；之后由 Runtime.Close 关闭。
	var r *Runtime
	defer func() {
		if resultErr != nil && r == nil {
			if opts.network.gateway != nil {
				opts.network.gateway.Close()
			}
			if opts.network.localDNS != nil {
				opts.network.localDNS.Close()
			}
		}
	}()
	k := &kernel.Kernel{Platform: plat, AllowSUID: opts.allowSUID}
	if memory == nil {
		memory, err = newMemoryFile()
		if err != nil {
			return nil, fmt.Errorf("boot: 内存文件: %w", err)
		}
	}
	k.SetMemoryFile(memory)
	vdso, err := loader.PrepareVDSO(memory)
	if err != nil {
		return nil, fmt.Errorf("boot: vDSO: %w", err)
	}
	timekeeper := kernel.NewTimekeeper()
	params := kernel.NewVDSOParamPage(memory, vdso.ParamPage.FileRange())
	timekeeper.SetClocks(sentrytime.NewCalibratedClocks(false), params)
	domainname := spec.Domainname
	if domainname == "" {
		// OCI 未指定时沿用 Linux 初始 UTS 域名，避免 uname 返回空值。
		domainname = "(none)"
	}
	if err := k.Init(kernel.InitKernelArgs{
		FeatureSet:           cpuid.HostFeatureSet().Fixed(),
		Timekeeper:           timekeeper,
		RootUserNamespace:    rootCreds.UserNamespace,
		RootNetworkNamespace: stack,
		ApplicationCores:     uint(numCPU),
		Vdso:                 vdso,
		VdsoParams:           params,
		RootUTSNamespace:     kernel.NewUTSNamespace(spec.Hostname, domainname, userNS),
		RootIPCNamespace:     kernel.NewIPCNamespace(userNS),
		RootPIDNamespace:     kernel.NewRootPIDNamespace(userNS),
		MaxFDLimit:           kernel.MaxFdLimit,
		Cgroup2FSInit:        cgroup2fs.NewFilesystem,
	}); err != nil {
		return nil, fmt.Errorf("boot: Kernel.Init: %w", err)
	}
	if opts.multiContainer {
		k.RootPIDNamespace().ReserveInitTID()
	}
	decorfsType, err := decorfs.NewFilesystemType(dataDir)
	if err != nil {
		return nil, fmt.Errorf("boot: 创建 decorfs: %w", err)
	}
	formats, err := registerFilesystems(k, taskCreds, decorfsType)
	if err != nil {
		// Kernel.Release 要求所有断开挂载均已建立；部分装配状态
		// 不能安全调用它。角色引导失败时宿主进程监督者负责退出。
		decorfsType.Release(k.SupervisorContext())
		return nil, err
	}
	devices, err := installDevices(k, opts, runtimeOpts)
	if err != nil {
		decorfsType.Release(k.SupervisorContext())
		return nil, err
	}
	ctx := k.SupervisorContext()
	var pidNS *kernel.PIDNamespace
	if opts.multiContainer {
		pidNS = k.RootPIDNamespace().NewChild(ctx, k, userNS)
	} else {
		pidNS = k.RootPIDNamespace()
		pidNS.IncRef()
	}
	utsNS := k.RootUTSNamespace()
	utsNS.IncRef()
	ipcNS := k.RootIPCNamespace()
	ipcNS.IncRef()
	r = &Runtime{
		containerState: containerState{
			Spec: spec, TaskCreds: taskCreds,
			pidNS: pidNS, utsNS: utsNS, ipcNS: ipcNS,
			fontsEnabled:   opts.fontsEnabled,
			caCertsEnabled: opts.caCertsEnabled,
		},
		Kernel: k, RootCreds: rootCreds,
		UserNS: userNS, multiContainer: opts.multiContainer,
		devices:            devices,
		resources:          resources,
		dataDir:            dataDir,
		hostFontImages:     hostFontImages,
		hostSystemFonts:    slices.Clone(runtimeOpts.HostSystemFonts),
		hostSystemFontsSet: runtimeOpts.HostSystemFontsSet,
		caCertsPEM:         caCertsPEM,
		decorfs:            decorfsType,
		sources:            sources,
		gateway:            opts.network.gateway,
		localDNS:           opts.network.localDNS,
		hostBinder:         opts.network.hostBinder,
	}
	defer func() {
		if resultErr != nil {
			r.Close()
			memory = nil // Close releases the Kernel's MemoryFile.
		}
	}()
	if _, err := r.ensureErofsMountLocked(mountspec.CoreImageName); err != nil {
		return nil, fmt.Errorf("boot: 挂载运行资源 %q: %w", mountspec.CoreImageName, err)
	}
	installSystemFormats(formats)
	if hasCgroupMount(spec) {
		if err := r.initCgroups(spec); err != nil {
			return nil, err
		}
	}
	r.wireAddressSpaceDeath(plat)
	return r, nil
}

type addressSpaceDeathNotifier interface {
	SetAddressSpaceDiedCallback(func(platform.AddressSpace))
}

func (r *Runtime) wireAddressSpaceDeath(plat platform.Platform) {
	if notifier, ok := plat.(addressSpaceDeathNotifier); ok {
		notifier.SetAddressSpaceDiedCallback(r.killTasksOnDeadAddressSpace)
	}
}

func (r *Runtime) clearAddressSpaceDeath() {
	if r.Kernel == nil {
		return
	}
	if notifier, ok := r.Kernel.Platform.(addressSpaceDeathNotifier); ok {
		notifier.SetAddressSpaceDiedCallback(nil)
	}
}

// killTasksOnDeadAddressSpace sends a forced SIGKILL to every ThreadGroup whose
// active MemoryManager uses deadAS, waking tasks blocked inside kernel syscalls
// when their hosted executor dies unexpectedly. Must not acquire Kernel.extMu
// (NewAddressSpace may dispose an idle dead executor while Kernel.extMu is held).
func (r *Runtime) killTasksOnDeadAddressSpace(deadAS platform.AddressSpace) {
	if deadAS == nil || r.closed.Load() || r.Kernel == nil {
		return
	}
	var targets []*kernel.ThreadGroup
	for _, tg := range r.Kernel.TaskSet().Root.ThreadGroups() {
		matched := false
		tg.ForEachTask(func(t *kernel.Task) bool {
			t.WithMuLocked(func(task *kernel.Task) {
				if taskMM := task.MemoryManager(); taskMM != nil && taskMM.AddressSpace() == deadAS {
					matched = true
				}
			})
			return !matched
		})
		if matched {
			targets = append(targets, tg)
		}
	}
	for _, tg := range targets {
		_ = tg.SendForcedSignal(&linux.SignalInfo{Signo: int32(linux.SIGKILL)})
	}
}

// Close 先终止全部 task 并等待退出,再释放内核和导入的文件引用。
// 同步返回表示清理已完成,并发调用者也等待同一次关闭完成。
func (r *Runtime) Close() {
	if r == nil {
		return
	}
	r.closeMu.Lock()
	defer r.closeMu.Unlock()
	if r.closed.CompareAndSwap(false, true) {
		r.clearAddressSpaceDeath()
		// 等待在途 Stage/Start/Exec/Signal 完成。closed 阻止后来的
		// 控制调用访问释放中的 Kernel,但不持 r.mu 等待 task 退出,
		// 让 Runtime.Wait 可以及时收取终态。
		r.mu.Lock()
		r.kernelIO.cancelLocked()
		started := r.started
		if started {
			r.Kernel.Kill(linux.WaitStatusTerminationSignal(linux.SIGKILL))
			if r.paused {
				r.Kernel.Unpause()
				r.paused = false
			}
		}
		r.mu.Unlock()
		r.kernelIO.wait()
		if started {
			r.Kernel.WaitExited()
			// Task 的终态和异步 I/O goroutine 的回收是两件事。
			// 最后一次暂停等待全部 I/O 停止,随后内核不再恢复。
			r.Kernel.Pause()
		}
		if r.gateway != nil {
			r.gateway.Close()
		}
		if r.localDNS != nil {
			r.localDNS.Close()
		}
		r.mu.Lock()
		r.removeRedirectsLocked()
		r.removeLinksLocked()
		subs := r.subs
		r.subs = nil
		erofsMounts := r.erofsMounts
		r.erofsMounts = nil
		coreSubmounts := r.coreSubmounts
		r.coreSubmounts = nil
		fontsMount := r.fontsMount
		r.fontsMount = nil
		r.mu.Unlock()
		ctx := r.Kernel.SupervisorContext()
		for _, sub := range subs {
			sub.release(ctx)
		}
		if r.fdTable != nil {
			r.fdTable.DecRef(ctx)
		}
		r.devices.close(r.Kernel)
		if fontsMount != nil {
			fontsMount.DecRef(ctx)
		}
		for _, mnt := range erofsMounts {
			mnt.DecRef(ctx)
		}
		for _, mnt := range coreSubmounts {
			mnt.DecRef(ctx)
		}
		r.release(ctx)
		r.Kernel.Release()
	}
}
