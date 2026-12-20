//go:build linux || android

package boot

import (
	stdcontext "context"
	"fmt"
	"math"
	"path"
	"strconv"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/binfmt"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/ntsync"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/shim"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/v4l2"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/vinput"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/virtgpu"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/vtpm"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/checkpoint"
	"gvisor.dev/gvisor/pkg/sentry/control"
	"gvisor.dev/gvisor/pkg/sentry/control/controlapi"
	"gvisor.dev/gvisor/pkg/sentry/devices/memdev"
	"gvisor.dev/gvisor/pkg/sentry/devices/ttydev"
	"gvisor.dev/gvisor/pkg/sentry/devices/tundev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroupfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/dev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devpts"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devtmpfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/erofs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/fuse"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/host"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/mqfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/overlay"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/proc"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type registerDeviceConfig struct {
	virtgpuSocket string
	kmsSocket     string
	inputSocket   string
	codecSocket   string
	cameraSocket  string
	tpmSocket     string
	ensureCodec   v4l2.EnsureHostFunc
	ensureCamera  v4l2.EnsureHostFunc
	ahbBroker     *hostdev.AhbBroker
}

type registeredDevices struct {
	formats     *binfmt.Registry
	gpuDev      *virtgpu.Device
	inputHub    *vinput.Hub
	tpmDev      *vtpm.Device
	v4l2Nodes   []v4l2.SysfsNode
	codecActive bool
}

func registerFilesystems(k *kernel.Kernel, owner *auth.Credentials, decorfsType *decorfs.FilesystemType, cfg registerDeviceConfig) (registeredDevices, error) {
	var out registeredDevices
	vfsObj := k.VFS()
	userMount := &vfs.RegisterFilesystemTypeOptions{AllowUserMount: true, AllowUserList: true}
	vfsObj.MustRegisterFilesystemType(cgroupfs.Name, &cgroupfs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(cgroup2fs.Name, &cgroup2fs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(devpts.Name, &devpts.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(dev.Name, &dev.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	vfsObj.MustRegisterFilesystemType(devtmpfs.Name, &devtmpfs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(erofs.Name, &erofs.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{AllowUserList: true})
	vfsObj.MustRegisterFilesystemType(fuse.Name, &fuse.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(decorfs.Name, decorfsType, &vfs.RegisterFilesystemTypeOptions{AllowUserList: true})
	vfsObj.MustRegisterFilesystemType(mqfs.Name, &mqfs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(overlay.Name, &overlay.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(proc.Name, &proc.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(sys.Name, &sys.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(tmpfs.Name, &tmpfs.FilesystemType{}, userMount)
	if err := memdev.Register(vfsObj); err != nil {
		return out, fmt.Errorf("boot: 注册内存设备: %w", err)
	}
	if err := ttydev.Register(vfsObj); err != nil {
		return out, fmt.Errorf("boot: 注册终端设备: %w", err)
	}
	if err := tundev.Register(vfsObj); err != nil {
		return out, fmt.Errorf("boot: 注册虚拟 TUN: %w", err)
	}
	if err := fuse.Register(vfsObj); err != nil {
		return out, fmt.Errorf("boot: 注册虚拟 FUSE: %w", err)
	}
	if err := (ntsync.Device{}).Register(vfsObj); err != nil {
		return out, fmt.Errorf("boot: 注册 NT 同步设备: %w", err)
	}
	if err := (shim.Device{}).Register(vfsObj); err != nil {
		return out, fmt.Errorf("boot: 注册执行设备: %w", err)
	}
	ok := false
	defer func() {
		if !ok {
			if out.tpmDev != nil {
				out.tpmDev.Close()
			}
			if out.inputHub != nil {
				out.inputHub.Close()
			}
			if out.gpuDev != nil {
				out.gpuDev.Close()
			}
		}
	}()
	if cfg.virtgpuSocket != "" {
		out.gpuDev = virtgpu.NewDevice(k.SupervisorContext(), k.RootNetworkNamespace(), k.MonotonicClock(), cfg.virtgpuSocket, cfg.kmsSocket, cfg.ahbBroker)
		if err := out.gpuDev.Register(vfsObj); err != nil {
			return out, fmt.Errorf("boot: 注册虚拟 DRM 设备: %w", err)
		}
		out.inputHub = vinput.NewHub(cfg.inputSocket, k.MonotonicClock(), k.RealtimeClock())
		if err := out.inputHub.Register(vfsObj); err != nil {
			return out, fmt.Errorf("boot: 注册虚拟输入设备: %w", err)
		}
	}
	v4l2Nodes, codecActive, err := registerV4L2Devices(vfsObj, cfg)
	if err != nil {
		return out, err
	}
	out.v4l2Nodes = v4l2Nodes
	out.codecActive = codecActive
	if cfg.tpmSocket != "" {
		out.tpmDev = vtpm.NewDevice(cfg.tpmSocket)
		if err := out.tpmDev.Register(vfsObj); err != nil {
			return out, fmt.Errorf("boot: 注册虚拟 TPM 2.0 设备: %w", err)
		}
	}
	formats, err := binfmt.Install(k, vfsObj, owner)
	if err != nil {
		return out, fmt.Errorf("boot: 注册 binfmt_misc: %w", err)
	}
	out.formats = formats
	hostFS, err := host.NewFilesystem(vfsObj)
	if err != nil {
		return out, fmt.Errorf("boot: 创建 host FD 文件系统: %w", err)
	}
	defer hostFS.DecRef(k.SupervisorContext())
	k.SetHostMount(vfsObj.NewDisconnectedMount(hostFS, nil, &vfs.MountOptions{}))
	ok = true
	return out, nil
}

func registerV4L2Devices(vfsObj *vfs.VirtualFilesystem, cfg registerDeviceConfig) ([]v4l2.SysfsNode, bool, error) {
	var nodes []v4l2.SysfsNode
	codecActive := false
	if cfg.codecSocket != "" {
		probe, err := v4l2.ProbeCodec(stdcontext.Background(), cfg.codecSocket, cfg.ensureCodec)
		if err != nil {
			log.Warningf("boot: 探测硬编解码器 %q 失败: %v", cfg.codecSocket, err)
		} else {
			if probe.HasDecoder {
				dec := v4l2.NewDecoderDevice(cfg.codecSocket, cfg.ensureCodec, cfg.ahbBroker)
				if err := dec.Register(vfsObj); err != nil {
					return nil, false, fmt.Errorf("boot: 注册虚拟 V4L2 视频解码节点: %w", err)
				}
				nodes = append(nodes, dec.SysfsNode())
				codecActive = true
			}
			if probe.HasEncoder {
				enc := v4l2.NewEncoderDevice(cfg.codecSocket, cfg.ensureCodec, cfg.ahbBroker)
				if err := enc.Register(vfsObj); err != nil {
					return nil, false, fmt.Errorf("boot: 注册虚拟 V4L2 视频编码节点: %w", err)
				}
				nodes = append(nodes, enc.SysfsNode())
				codecActive = true
			}
		}
	}
	if cfg.cameraSocket != "" {
		cameras, err := v4l2.ProbeCameras(stdcontext.Background(), cfg.cameraSocket, cfg.ensureCamera)
		if err != nil {
			log.Warningf("boot: 探测摄像头 %q 失败: %v", cfg.cameraSocket, err)
		} else {
			for i, info := range cameras {
				minor := uint32(v4l2.CameraMinorBase + i)
				if minor >= v4l2.DecoderMinor {
					break
				}
				cam := v4l2.NewCameraDevice(cfg.cameraSocket, minor, info, cfg.ensureCamera, cfg.ahbBroker)
				if err := cam.Register(vfsObj); err != nil {
					return nil, false, fmt.Errorf("boot: 注册虚拟 V4L2 摄像头节点 video%d: %w", minor, err)
				}
				nodes = append(nodes, cam.SysfsNode())
			}
		}
	}
	return nodes, codecActive, nil
}

var resourceImageCheckpointID = checkpoint.ResourceID{
	ContainerName: "asl",
	Path:          mountspec.ImageName,
}

func mountResourceImage(k *kernel.Kernel, creds *auth.Credentials, resources assets.Resources) (*vfs.Mount, error) {
	imgFD, err := resources.OpenImageFD()
	if err != nil {
		return nil, fmt.Errorf("打开镜像 FD: %w", err)
	}
	// MountDisconnected transfers ownership of imgFD to fsimpl/erofs on both
	// success and error paths once GetFilesystem parses ifd.
	opts := &vfs.MountOptions{
		ReadOnly: true,
		GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true,
			Data:          fmt.Sprintf("ifd=%d", imgFD),
			InternalData: erofs.InternalFilesystemOptions{
				UniqueID: resourceImageCheckpointID,
			},
		},
	}
	return k.VFS().MountDisconnected(k.SupervisorContext(), creds, mountspec.ImageName, erofs.Name, opts)
}

func restoreResourceMount(k *kernel.Kernel, creds *auth.Credentials, mns *vfs.MountNamespace) (*vfs.Mount, error) {
	ctx := k.SupervisorContext()
	mnsRoot := mns.Root(ctx)
	defer mnsRoot.DecRef(ctx)
	vd, err := k.VFS().GetDentryAt(ctx, creds, &vfs.PathOperation{
		Root:  mnsRoot,
		Start: mnsRoot,
		Path:  fspath.Parse(mountspec.MountPath),
	}, &vfs.GetDentryOptions{})
	if err != nil {
		return nil, fmt.Errorf("boot: 恢复运行资源挂载 %q: %w", mountspec.MountPath, err)
	}
	defer vd.DecRef(ctx)
	return k.VFS().NewDisconnectedMount(vd.Mount().Filesystem(), vd.Dentry(), &vfs.MountOptions{ReadOnly: true}), nil
}

func (r *Runtime) isResourceSource(source string) bool {
	root := mountspec.SourcePath(r.dataDir)
	clean := path.Clean(source)
	return clean == root || strings.HasPrefix(clean, root+"/")
}

func (r *Runtime) bindResource(namespace *vfs.MountNamespace, sourcePath, destination string) error {
	if r.resourceMount == nil {
		return fmt.Errorf("boot: 运行资源镜像未挂载")
	}
	root := mountspec.SourcePath(r.dataDir)
	clean := path.Clean(sourcePath)
	rel := "/"
	if clean != root {
		suffix, ok := strings.CutPrefix(clean, root+"/")
		if !ok {
			return fmt.Errorf("boot: 非法运行资源路径 %q", sourcePath)
		}
		rel = "/" + suffix
	}
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	sourceRoot := vfs.MakeVirtualDentry(r.resourceMount, r.resourceMount.Root())
	source, err := fs.GetDentryAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root: sourceRoot, Start: sourceRoot, Path: fspath.Parse(rel),
	}, &vfs.GetDentryOptions{})
	if err != nil {
		return fmt.Errorf("boot: 查找运行资源 %q: %w", sourcePath, err)
	}
	defer source.DecRef(ctx)
	mount := fs.NewDisconnectedMount(source.Mount().Filesystem(), source.Dentry(), &vfs.MountOptions{ReadOnly: true})
	defer mount.DecRef(ctx)
	namespaceRoot := namespace.Root(ctx)
	defer namespaceRoot.DecRef(ctx)
	return fs.ConnectMountAt(ctx, r.RootCreds, mount, &vfs.PathOperation{
		Root: namespaceRoot, Start: namespaceRoot, Path: fspath.Parse(destination),
	})
}

// initCgroups uses runsc's per-controller internal mounts. Only an OCI v1
// request binds these controllers; a v2-only container keeps its controllers.
func (r *Runtime) initCgroups(spec *specs.Spec) error {
	ctx := r.Kernel.SupervisorContext()
	fsObj := r.Kernel.VFS()
	for _, ctrl := range kernel.CgroupCtrls {
		defaults := make(map[string]int64)
		if spec != nil && spec.Linux != nil && spec.Linux.Resources != nil {
			resources := spec.Linux.Resources
			switch ctrl {
			case kernel.CgroupControllerCPU:
				if cpu := resources.CPU; cpu != nil {
					if cpu.Shares != nil && *cpu.Shares > 0 {
						if *cpu.Shares > math.MaxInt64 {
							return fmt.Errorf("boot: cgroup CPU shares exceeds int64")
						}
						defaults["cpu.shares"] = int64(*cpu.Shares)
					}
					if cpu.Quota != nil && *cpu.Quota > 0 {
						defaults["cpu.cfs_quota_us"] = *cpu.Quota
					}
					if cpu.Period != nil && *cpu.Period > 0 {
						if *cpu.Period > math.MaxInt64 {
							return fmt.Errorf("boot: cgroup CPU period exceeds int64")
						}
						defaults["cpu.cfs_period_us"] = int64(*cpu.Period)
					}
				}
			case kernel.CgroupControllerMemory:
				if memory := resources.Memory; memory != nil {
					if memory.Limit != nil && *memory.Limit > 0 {
						defaults["memory.limit_in_bytes"] = *memory.Limit
					}
					if memory.Reservation != nil && *memory.Reservation > 0 {
						defaults["memory.soft_limit_in_bytes"] = *memory.Reservation
					}
				}
			}
		}
		opts := &vfs.MountOptions{GetFilesystemOptions: vfs.GetFilesystemOptions{
			Data: string(ctrl), InternalMount: true,
			InternalData: &cgroupfs.InternalData{DefaultControlValues: defaults},
		}}
		fs, root, err := fsObj.NewFilesystem(ctx, r.RootCreds, "cgroup", cgroupfs.Name, opts)
		if err != nil {
			return fmt.Errorf("boot: initialize cgroup %s: %w", ctrl, err)
		}
		mount := fsObj.NewDisconnectedMount(fs, root, opts)
		if err := fsObj.SetMountPropagation(mount, linux.MS_PRIVATE, false); err != nil {
			mount.DecRef(ctx)
			root.DecRef(ctx)
			fs.DecRef(ctx)
			return err
		}
		r.Kernel.AddCgroupMount(string(ctrl), &kernel.CgroupMount{Fs: fs, Root: root, Mount: mount})
	}
	return nil
}

func (r *Runtime) ReadCgroupControl(controller, groupPath, name string) (string, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if err := r.requireKernelLocked(); err != nil {
		return "", err
	}
	cgroups := control.Cgroups{Kernel: r.Kernel}
	file := controlapi.CgroupControlFile{Controller: controller, Path: groupPath, Name: name}
	request := &controlapi.CgroupsReadArgs{Args: []controlapi.CgroupsReadArg{{File: file}}}
	var results controlapi.CgroupsResults
	if err := cgroups.ReadControlFiles(request, &results); err != nil {
		return "", err
	}
	value, err := results.Results[0].Unpack()
	if err != nil {
		return "", fmt.Errorf("boot: 读取容器 %q 的 cgroup %q %q %q: %w", r.ID, controller, groupPath, name, err)
	}
	return value, nil
}

func (r *Runtime) WriteCgroupControl(controller, groupPath, name, value string) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if err := r.requireKernelLocked(); err != nil {
		return err
	}
	return r.writeCgroupControlLocked(controller, groupPath, name, value)
}

func (r *Runtime) writeCgroupControlLocked(controller, groupPath, name, value string) error {
	// gVisor's cgroupInode.WriteControl only accepts stubControllerFile
	// (cpu.*, memory.*) and rejects newControllerWritableFile controls such as
	// pids.max and cpuset.cpus. Writing through the internal controller mount
	// reaches every writable cgroup v1 control file via VFS.
	if !r.Kernel.Cgroup2FS().EverMounted() {
		if cm := r.Kernel.GetCgroupMount(controller); cm != nil {
			return r.writeCgroupV1FileLocked(cm, controller, groupPath, name, value)
		}
	}
	cgroups := control.Cgroups{Kernel: r.Kernel}
	file := controlapi.CgroupControlFile{Controller: controller, Path: groupPath, Name: name}
	request := &controlapi.CgroupsWriteArgs{Args: []controlapi.CgroupsWriteArg{{File: file, Value: value}}}
	var results controlapi.CgroupsResults
	if err := cgroups.WriteControlFiles(request, &results); err != nil {
		return err
	}
	if err := results.Results[0].AsError(); err != nil {
		return fmt.Errorf("boot: 写入容器 %q 的 cgroup %q %q %q: %w", r.ID, controller, groupPath, name, err)
	}
	return nil
}

func (r *Runtime) writeCgroupV1FileLocked(cm *kernel.CgroupMount, controller, groupPath, name, value string) error {
	ctx := r.Kernel.SupervisorContext()
	root := vfs.MakeVirtualDentry(cm.Mount, cm.Root)
	pop := &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse(path.Join("/", groupPath, name)),
	}
	fd, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, pop, &vfs.OpenOptions{Flags: linux.O_WRONLY})
	if err != nil {
		return fmt.Errorf("boot: 写入容器 %q 的 cgroup %q %q %q: %w", r.ID, controller, groupPath, name, err)
	}
	defer fd.DecRef(ctx)
	n, err := fd.Write(ctx, usermem.BytesIOSequence([]byte(value)), vfs.WriteOptions{})
	if err != nil {
		return fmt.Errorf("boot: 写入容器 %q 的 cgroup %q %q %q: %w", r.ID, controller, groupPath, name, err)
	}
	if n != int64(len(value)) {
		return fmt.Errorf("boot: 写入容器 %q 的 cgroup %q %q %q: short write (%d/%d)", r.ID, controller, groupPath, name, n, len(value))
	}
	return nil
}

// UpdatePidsLimit applies a limit to the guest init's cgroup v2 node.
func (r *Runtime) UpdatePidsLimit(limit int64) error {
	if limit <= 0 {
		return fmt.Errorf("boot: 容器 %q 的 pids 限额 %d 须为正整数", r.ID, limit)
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if err := r.requireRunningLocked(); err != nil {
		return err
	}
	group := r.cgroup2Node()
	if group == nil || group.Path() == "/" {
		return fmt.Errorf("boot: 容器 %q 的 init 须位于启用 pids 控制器的 guest cgroup v2 子组", r.ID)
	}
	if err := group.WriteControl(r.Kernel.SupervisorContext(), "pids.max", strconv.FormatInt(limit, 10)); err != nil {
		return fmt.Errorf("boot: 容器 %q 的 cgroup v2 %q 写入 pids.max=%d: %w", r.ID, group.Path(), limit, err)
	}
	return nil
}
