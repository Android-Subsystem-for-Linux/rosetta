//go:build linux || android

package boot

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"path"
	"slices"
	"strconv"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/binfmt"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/powersupply"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/vtpm"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/checkpoint"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/erofs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/host"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/socket/netstack"
	sentrytime "gvisor.dev/gvisor/pkg/sentry/time"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/state"
	"gvisor.dev/gvisor/pkg/state/statefile"
)

// Statefile metadata written by Checkpoint and checked by Restore.
const (
	// metadataContainer is the container ID inside the saved kernel: task
	// container IDs, cgroup paths and stdio restore keys keep it, so a restore
	// under another Supervisor container ID needs no remapping.
	metadataContainer = "asl.container"
	// metadataMounts pins the OCI root and mounts; decorfs reopens saved dentries
	// below the same sources.
	metadataMounts = "asl.mounts"
	// metadataResourceImages records the sorted names of EROFS resource images
	// mounted in the saved kernel so Restore opens those exact FDs.
	metadataResourceImages = "asl.resource-images"
	// metadataCACerts records whether the saved root container enabled
	// dev.asl.ca-certs so Restore verifies consistency and refreshes the bundle.
	metadataCACerts = "asl.ca-certs"
)

func parseResourceImages(raw string) ([]string, error) {
	if raw == "" {
		return nil, fmt.Errorf("boot: checkpoint 镜像缺少 %s 元数据", metadataResourceImages)
	}
	var images []string
	if err := json.Unmarshal([]byte(raw), &images); err != nil {
		return nil, fmt.Errorf("boot: 解析 %s 元数据: %w", metadataResourceImages, err)
	}
	if len(images) == 0 {
		return nil, fmt.Errorf("boot: checkpoint %s 列表为空", metadataResourceImages)
	}
	seen := make(map[string]struct{}, len(images))
	for _, name := range images {
		if name == "" || strings.HasPrefix(name, "/") || path.Clean(name) != name || strings.HasPrefix(name, "..") {
			return nil, fmt.Errorf("boot: checkpoint 含非法运行资源镜像名 %q", name)
		}
		if _, dup := seen[name]; dup {
			return nil, fmt.Errorf("boot: checkpoint 含重复运行资源镜像名 %q", name)
		}
		seen[name] = struct{}{}
	}
	return images, nil
}

// stateCause returns the error a save or load panicked with. The state
// package's errors embed goroutine traces and the offending object; those go
// to the log instead of the caller.
func stateCause(err error) error {
	var wrapped *state.ErrState
	if !errors.As(err, &wrapped) {
		return err
	}
	log.Warningf("boot: checkpoint 状态编解码失败: %v", err)
	for errors.As(err, &wrapped) {
		err = wrapped.Unwrap()
	}
	return err
}

func mountFingerprint(spec *specs.Spec, sources Sources) (string, error) {
	data, err := json.Marshal(struct {
		Root    *specs.Root
		Mounts  []specs.Mount
		Sources Sources
	}{spec.Root, spec.Mounts, sources})
	return string(data), err
}

func (r *Runtime) validateCheckpointLocked() error {
	if !r.started || r.exited || r.closed.Load() {
		return fmt.Errorf("boot: 容器未运行，不能 checkpoint")
	}
	if len(r.subs) > 0 {
		return fmt.Errorf("boot: 存在子容器，不支持 checkpoint")
	}
	if err := r.devices.validateCheckpoint(r.Spec); err != nil {
		return err
	}
	fontsOn, err := fontsEnabled(r.Spec)
	if err != nil {
		return err
	}
	if r.fontsEverMounted || fontsOn {
		return fmt.Errorf("boot: 开启宿主机字体共享的容器不支持 checkpoint")
	}
	if _, ok := r.Kernel.RootNetworkNamespace().Stack().(*netstack.Stack); !ok {
		return fmt.Errorf("boot: host 网络模式不支持 checkpoint")
	}
	return nil
}

// Checkpoint saves the running kernel to w. metadata is stored in the
// statefile header next to the entries Restore checks; commit runs once the
// statefile is complete. Unless resume is set, all tasks then exit with status
// 0, as after runsc checkpoint. If saving or commit fails the kernel resumes.
func (r *Runtime) Checkpoint(w io.Writer, commit func() error, metadata map[string]string, resume bool) error {
	r.mu.Lock()
	if r.checkpointing {
		r.mu.Unlock()
		return fmt.Errorf("boot: checkpoint 已在进行中")
	}
	if err := r.validateCheckpointLocked(); err != nil {
		r.mu.Unlock()
		return err
	}
	mounts, err := mountFingerprint(r.Spec, r.sources)
	if err != nil {
		r.mu.Unlock()
		return err
	}
	// Block new kernelIO registrations and wait for in-flight operations outside
	// r.mu so callers holding kernelIO that acquire r.mu (e.g. ReadFile/Extract)
	// cannot AB-BA deadlock with Checkpoint.
	r.checkpointing = true
	r.kernelIO.cancelLocked()
	r.mu.Unlock()
	r.kernelIO.wait()

	r.mu.Lock()
	defer func() {
		r.checkpointing = false
		r.mu.Unlock()
	}()
	if err := r.validateCheckpointLocked(); err != nil {
		return err
	}
	resourceImages, err := json.Marshal(r.mountedResourceImagesLocked())
	if err != nil {
		return fmt.Errorf("boot: 编码运行资源镜像清单: %w", err)
	}
	header := maps.Clone(metadata)
	if header == nil {
		header = make(map[string]string)
	}
	maps.Copy(header, statefile.CompressionLevelFlateBestSpeed.ToMetadata())
	header[metadataContainer] = r.ID
	header[metadataMounts] = mounts
	header[metadataResourceImages] = string(resourceImages)
	header[metadataCACerts] = strconv.FormatBool(r.caCertsEnabled)

	k := r.Kernel
	ctx := k.SupervisorContext()
	k.Pause()
	k.ReceiveTaskStates()
	defer k.Unpause()
	r.devices.power.LockForCheckpoint()
	defer r.devices.power.UnlockAfterCheckpoint()
	if r.devices.tpm != nil {
		if err := r.devices.tpm.PrepareCheckpoint(); err != nil {
			return fmt.Errorf("boot: 保存 TPM 状态: %w", err)
		}
		defer r.devices.tpm.ClearCheckpointSnapshot()
	}
	stateFile, err := statefile.NewWriter(w, nil, header)
	if err != nil {
		return fmt.Errorf("boot: checkpoint statefile: %w", err)
	}
	// Always save as for a resumed kernel: a non-resuming save would remove
	// the network configuration while encoding, so the kernel could not
	// continue after a failed save or commit. Restore rebuilds the links
	// either way. SaveTo owns and closes stateFile.
	if err := k.SaveTo(ctx, stateFile, nil, nil, true, true, nil, vfs.PrepareSaveOptions{}, nil); err != nil {
		k.BeforeResume(ctx)
		return fmt.Errorf("boot: 保存内核: %w", stateCause(err))
	}
	if err := commit(); err != nil {
		k.BeforeResume(ctx)
		return fmt.Errorf("boot: 写入 checkpoint 镜像: %w", err)
	}
	k.SetSaveSuccess(false)
	if resume {
		k.BeforeResume(ctx)
		return nil
	}
	k.Kill(linux.WaitStatusExit(0))
	if r.paused {
		// Tasks stopped by the container pause must run to observe the kill.
		k.Unpause()
		r.paused = false
	}
	return nil
}

// Image is an opened checkpoint statefile.
type Image struct {
	reader   statefile.Reader
	Metadata map[string]string
}

// OpenImage reads the statefile header at path.
func OpenImage(path string) (*Image, error) {
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	reader, metadata, err := statefile.NewReader(file, nil)
	if err != nil {
		_ = file.Close()
		return nil, fmt.Errorf("boot: checkpoint 镜像 %q: %w", path, err)
	}
	if metadata[metadataContainer] == "" || metadata[metadataMounts] == "" ||
		metadata[metadataResourceImages] == "" || metadata[metadataCACerts] == "" {
		_ = reader.Close()
		return nil, fmt.Errorf("boot: %q 不是 ASL checkpoint 镜像", path)
	}
	return &Image{reader: reader, Metadata: metadata}, nil
}

// Close releases the statefile.
func (i *Image) Close() error { return i.reader.Close() }

// Restore rebuilds the kernel saved in image. spec must use the saved root
// and mounts; its process is ignored because the image contains the running
// tasks. The returned Runtime is staged with stdio as the new init stdio;
// Start resumes all tasks. Processes started by Exec are killed, since their
// callers no longer exist.
//
// Restore owns memory. A failure after loading begins leaves a partially
// restored kernel that is not released; as for New, the hosting process exits.
func Restore(plat platform.Platform, spec *specs.Spec, memory *pgalloc.MemoryFile, resources assets.Resources, dataDir string, sources Sources, image *Image, stdio [3]int) (*Runtime, error) {
	return RestoreWithOptions(plat, spec, memory, resources, dataDir, sources, image, stdio, RuntimeOptions{})
}

// RestoreWithOptions is like Restore with optional host runtime configuration
// such as HostFontImages for post-restore font-enabled subcontainers.
func RestoreWithOptions(plat platform.Platform, spec *specs.Spec, memory *pgalloc.MemoryFile, resources assets.Resources, dataDir string, sources Sources, image *Image, stdio [3]int, runtimeOpts RuntimeOptions) (result *Runtime, resultErr error) {
	loading := false
	defer func() {
		if resultErr != nil && !loading && memory != nil {
			memory.Destroy()
		}
	}()
	if resources == nil || plat == nil || memory == nil || image == nil || spec == nil || spec.Process == nil || spec.Root == nil {
		return nil, fmt.Errorf("boot: 缺少平台、镜像或 OCI 配置")
	}
	mounts, err := mountFingerprint(spec, sources)
	if err != nil {
		return nil, err
	}
	if saved := image.Metadata[metadataMounts]; saved != mounts {
		return nil, fmt.Errorf("boot: OCI root/mounts 与 checkpoint 不同: 镜像 %s，当前 %s", saved, mounts)
	}
	opts, err := parseKernelOptions(spec)
	if err != nil {
		return nil, err
	}
	if opts.network.mode == gateway.NetworkHost {
		return nil, fmt.Errorf("boot: host 网络模式不支持 restore")
	}
	if err := validateRestoreDevices(spec, opts); err != nil {
		return nil, err
	}
	hostFontImages, err := validateHostFontImages(runtimeOpts.HostFontImages)
	if err != nil {
		return nil, err
	}
	savedCACerts, err := strconv.ParseBool(image.Metadata[metadataCACerts])
	if err != nil {
		return nil, fmt.Errorf("boot: checkpoint %s 元数据非法 %q: %w", metadataCACerts, image.Metadata[metadataCACerts], err)
	}
	if savedCACerts != opts.caCertsEnabled {
		return nil, fmt.Errorf("boot: %s 与 checkpoint 不一致: 镜像 %t，当前 %t", mountspec.CACertsAnnotation, savedCACerts, opts.caCertsEnabled)
	}
	caCertsPEM, err := cloneValidatedCACertsPEM(opts.caCertsEnabled, runtimeOpts.CACertsPEM)
	if err != nil {
		return nil, err
	}
	if err := initProcessGlobals(); err != nil {
		return nil, err
	}
	if err := configureTotalMemory(spec); err != nil {
		return nil, err
	}
	resourceImages, err := parseResourceImages(image.Metadata[metadataResourceImages])
	if err != nil {
		return nil, err
	}
	limitSet, err := processLimitsFor(spec)
	if err != nil {
		return nil, err
	}
	id := image.Metadata[metadataContainer]
	k := &kernel.Kernel{Platform: plat}
	k.SetMemoryFile(memory)
	loading = true
	defer func() {
		if resultErr != nil && opts.network.gateway != nil {
			opts.network.gateway.Close()
		}
	}()
	powerHub := powersupply.NewHub(k, runtimeOpts.InitialPowerSupply)
	defer func() {
		if resultErr != nil {
			powerHub.Close()
		}
	}()
	restoreSysfs := &sys.CustomSysfs{}
	powerHub.PopulateSysfs(restoreSysfs)
	var decorfsType *decorfs.FilesystemType
	var vtpmDev *vtpm.Device
	if err := image.load(k, &opts.network, stdio, spec.Process.Terminal, dataDir, opts.tpmSocket, resources, resourceImages, restoreSysfs, &decorfsType, &vtpmDev); err != nil {
		return nil, err
	}
	defer func() {
		if resultErr != nil && vtpmDev != nil {
			vtpmDev.Close()
		}
	}()
	if opts.tpmSocket != "" && vtpmDev == nil {
		return nil, fmt.Errorf("boot: checkpoint 镜像不含 TPM 设备，无法启用 dev.asl.tpm")
	}
	userNS := k.RootUserNamespace()
	rootCreds, taskCreds, err := containerCredentials(spec, userNS)
	if err != nil {
		return nil, err
	}
	pidns := k.RootPIDNamespace()
	initTG := findContainerInit(pidns, id)
	if initTG == nil {
		return nil, fmt.Errorf("boot: 镜像中没有 init 进程")
	}
	for _, tg := range pidns.ThreadGroups() {
		if tg != initTG && tg.Leader() != nil && tg.Leader().Parent() == nil {
			if err := k.SendExternalSignalThreadGroup(tg, &linux.SignalInfo{Signo: int32(linux.SIGKILL)}); err != nil {
				return nil, fmt.Errorf("boot: 终止恢复的 exec 进程 %d: %w", pidns.IDOfThreadGroup(tg), err)
			}
		}
	}
	domainname := spec.Domainname
	if domainname == "" {
		domainname = "(none)"
	}
	leader := activeTask(initTG)
	if leader == nil {
		return nil, fmt.Errorf("boot: 镜像中没有存活的 init 线程")
	}
	leader.UTSNamespace().RestoreSpecValues(spec.Hostname, domainname)
	restoredPIDNS := leader.PIDNamespace()
	restoredPIDNS.IncRef()
	mns := leader.GetMountNamespace()
	cgroupNS := leader.GetCgroupNamespace()
	coreSubmounts, featureMounts, err := restoreResourceMounts(k, rootCreds, mns)
	if err != nil {
		ctx := k.SupervisorContext()
		if cgroupNS != nil {
			cgroupNS.DecRef(ctx)
		}
		mns.DecRef(ctx)
		restoredPIDNS.DecRef(ctx)
		return nil, err
	}
	cleanupRestored := func() {
		ctx := k.SupervisorContext()
		for _, m := range coreSubmounts {
			m.DecRef(ctx)
		}
		for _, m := range featureMounts {
			m.DecRef(ctx)
		}
		if cgroupNS != nil {
			cgroupNS.DecRef(ctx)
		}
		mns.DecRef(ctx)
		restoredPIDNS.DecRef(ctx)
	}
	if opts.caCertsEnabled {
		if err := refreshRestoredCACerts(k, rootCreds, mns, caCertsPEM); err != nil {
			cleanupRestored()
			return nil, err
		}
	}
	if err := powerHub.ReconcileRestoredMountNamespace(rootCreds, mns); err != nil {
		cleanupRestored()
		return nil, fmt.Errorf("boot: 对账恢复后的电源 udev 条目: %w", err)
	}
	powerHub.Start(rootCreds, mns)
	r := &Runtime{
		containerState: containerState{
			ID: id, Spec: spec, TaskCreds: taskCreds,
			rootMount:      mns,
			pidNS:          restoredPIDNS,
			utsNS:          leader.GetUTSNamespace(),
			ipcNS:          leader.GetIPCNamespace(),
			cgroupNS:       cgroupNS,
			cgroup2:        leader.Cgroup2(),
			limits:         limitSet,
			initTG:         initTG,
			initTTY:        initTG.TTY(),
			caCertsEnabled: opts.caCertsEnabled,
		},
		Kernel: k, RootCreds: rootCreds,
		UserNS: userNS, multiContainer: opts.multiContainer,
		devices:            kernelDeviceSet{tpm: vtpmDev, power: powerHub},
		resources:          resources,
		dataDir:            dataDir,
		erofsMounts:        featureMounts,
		coreSubmounts:      coreSubmounts,
		restoredImages:     resourceImages,
		hostFontImages:     hostFontImages,
		hostSystemFonts:    slices.Clone(runtimeOpts.HostSystemFonts),
		hostSystemFontsSet: runtimeOpts.HostSystemFontsSet,
		caCertsPEM:         caCertsPEM,
		decorfs:            decorfsType, sources: sources,
		staged: true, restored: true,
		gateway: opts.network.gateway,
	}
	r.wireAddressSpaceDeath(plat)
	return r, nil
}

// findContainerInit locates the init thread group of container id after
// restore, whether it ran in the root PID namespace or in a child PID
// namespace under multi-container mode.
func findContainerInit(root *kernel.PIDNamespace, id string) *kernel.ThreadGroup {
	if tg := root.ThreadGroupWithID(1); tg != nil {
		return tg
	}
	for _, tg := range root.ThreadGroups() {
		leader := tg.Leader()
		if leader == nil || leader.Parent() != nil {
			continue
		}
		if leader.ContainerID() == id && leader.PIDNamespace().IDOfThreadGroup(tg) == 1 {
			return tg
		}
	}
	return nil
}

// load reconnects process-local resources before starting restored tasks.
func (i *Image) load(k *kernel.Kernel, network *networkConfig, stdio [3]int, terminal bool, dataDir, tpmSocket string, resources assets.Resources, resourceImages []string, restoreSysfs *sys.CustomSysfs, decorfsType **decorfs.FilesystemType, vtpmDev **vtpm.Device) error {
	id := i.Metadata[metadataContainer]
	count := len(stdio)
	if terminal {
		count = 1
	}
	fdmap := make(map[checkpoint.ResourceID]int, count+len(resourceImages))
	erofsRanges := make(map[checkpoint.ResourceID]erofs.ImageRange, len(resourceImages))
	closeFDMap := func() {
		for _, fd := range fdmap {
			_ = unix.Close(fd)
		}
	}
	for guest := range count {
		source := stdio[guest]
		owned, err := unix.FcntlInt(uintptr(source), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			closeFDMap()
			return fmt.Errorf("boot: stdio %d 描述符 %d: %w", guest, source, err)
		}
		fdmap[host.MakeResourceID(id, guest)] = owned
	}
	for _, imageName := range resourceImages {
		slice, err := resources.OpenImage(imageName)
		if err != nil {
			closeFDMap()
			return fmt.Errorf("boot: 打开运行资源镜像 %q: %w", imageName, err)
		}
		resID := resourceImageCheckpointID(imageName)
		fdmap[resID] = slice.FD
		erofsRanges[resID] = erofs.ImageRange{
			Offset: slice.Offset,
			Size:   slice.Length,
		}
	}

	var formats *binfmt.Registry
	ctx := context.WithValues(k.SupervisorContext(), map[any]any{
		vfs.CtxRestoreFilesystemFDMap: fdmap,
		pgalloc.CtxMemoryFileMap:      make(map[checkpoint.ResourceID]*pgalloc.MemoryFile),
	})
	ctx = erofs.WithRestoreImageRanges(ctx, erofsRanges)
	ctx = decorfs.WithRestore(ctx, dataDir, decorfsType)
	ctx = binfmt.WithRestoredRegistry(ctx, &formats)
	ctx = vtpm.WithRestore(ctx, tpmSocket, vtpmDev)
	if restoreSysfs != nil {
		ctx = sys.WithRestoreCustomSysfs(ctx, restoreSysfs)
	}
	clocks := sentrytime.NewCalibratedClocks(false)
	if err := k.LoadFrom(ctx, i.reader, nil, nil, network, clocks, &vfs.CompleteRestoreOptions{}, nil); err != nil {
		return fmt.Errorf("boot: 加载内核: %w", stateCause(err))
	}
	if err := i.reader.Verify(); err != nil {
		return fmt.Errorf("boot: checkpoint 镜像校验: %w", err)
	}
	if formats == nil {
		return fmt.Errorf("boot: 镜像缺少 binfmt_misc 注册表")
	}
	if err := k.SetBinaryFormatHandler(formats); err != nil {
		return err
	}
	return nil
}
