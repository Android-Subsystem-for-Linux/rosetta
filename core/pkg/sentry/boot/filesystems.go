//go:build linux || android

package boot

import (
	"fmt"
	"math"
	"strconv"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/binfmt"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/ntsync"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/shim"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/decorfs"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/control"
	"gvisor.dev/gvisor/pkg/sentry/control/controlapi"
	"gvisor.dev/gvisor/pkg/sentry/devices/memdev"
	"gvisor.dev/gvisor/pkg/sentry/devices/ttydev"
	"gvisor.dev/gvisor/pkg/sentry/devices/tundev"
	cgroup2fs "gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroupfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/dev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devpts"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devtmpfs"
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
)

func registerFilesystems(k *kernel.Kernel, owner *auth.Credentials, decorfsType *decorfs.FilesystemType) (*binfmt.Registry, error) {
	vfsObj := k.VFS()
	userMount := &vfs.RegisterFilesystemTypeOptions{AllowUserMount: true, AllowUserList: true}
	vfsObj.MustRegisterFilesystemType(cgroupfs.Name, &cgroupfs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(cgroup2fs.Name, &cgroup2fs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(devpts.Name, &devpts.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(dev.Name, &dev.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	vfsObj.MustRegisterFilesystemType(devtmpfs.Name, &devtmpfs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(fuse.Name, &fuse.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(decorfs.Name, decorfsType, &vfs.RegisterFilesystemTypeOptions{AllowUserList: true})
	vfsObj.MustRegisterFilesystemType(mqfs.Name, &mqfs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(overlay.Name, &overlay.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(proc.Name, &proc.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(sys.Name, &sys.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(tmpfs.Name, &tmpfs.FilesystemType{}, userMount)
	if err := memdev.Register(vfsObj); err != nil {
		return nil, fmt.Errorf("boot: 注册内存设备: %w", err)
	}
	if err := ttydev.Register(vfsObj); err != nil {
		return nil, fmt.Errorf("boot: 注册终端设备: %w", err)
	}
	if err := tundev.Register(vfsObj); err != nil {
		return nil, fmt.Errorf("boot: 注册虚拟 TUN: %w", err)
	}
	if err := fuse.Register(vfsObj); err != nil {
		return nil, fmt.Errorf("boot: 注册虚拟 FUSE: %w", err)
	}
	if err := (ntsync.Device{}).Register(vfsObj); err != nil {
		return nil, fmt.Errorf("boot: 注册 NT 同步设备: %w", err)
	}
	if err := (shim.Device{}).Register(vfsObj); err != nil {
		return nil, fmt.Errorf("boot: 注册执行设备: %w", err)
	}
	formats, err := binfmt.Install(k, vfsObj, owner)
	if err != nil {
		return nil, fmt.Errorf("boot: 注册 binfmt_misc: %w", err)
	}
	hostFS, err := host.NewFilesystem(vfsObj)
	if err != nil {
		return nil, fmt.Errorf("boot: 创建 host FD 文件系统: %w", err)
	}
	defer hostFS.DecRef(k.SupervisorContext())
	k.SetHostMount(vfsObj.NewDisconnectedMount(hostFS, nil, &vfs.MountOptions{}))
	return formats, nil
}

// initCgroups uses runsc's per-controller internal mounts. Only an OCI v1
// request binds these controllers; a v2-only container keeps its controllers.
func (r *Runtime) initCgroups() error {
	ctx := r.Kernel.SupervisorContext()
	fsObj := r.Kernel.VFS()
	for _, ctrl := range kernel.CgroupCtrls {
		defaults := make(map[string]int64)
		if r.Spec.Linux != nil && r.Spec.Linux.Resources != nil {
			resources := r.Spec.Linux.Resources
			switch ctrl {
			case kernel.CgroupControllerCPU:
				if cpu := resources.CPU; cpu != nil {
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
				if memory := resources.Memory; memory != nil && memory.Limit != nil && *memory.Limit > 0 {
					defaults["memory.limit_in_bytes"] = *memory.Limit
				}
			}
		}
		opts := &vfs.MountOptions{GetFilesystemOptions: vfs.GetFilesystemOptions{
			Data: string(ctrl), InternalMount: true,
			InternalData: &cgroupfs.InternalData{DefaultControlValues: defaults},
		}}
		fs, root, err := fsObj.NewFilesystem(ctx, r.SetupCreds, "cgroup", cgroupfs.Name, opts)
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
	if err := r.requireRunningLocked(); err != nil {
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
	if err := r.requireRunningLocked(); err != nil {
		return err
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
	group := r.initTG.Leader().Cgroup2()
	if group == nil || group.Path() == "/" {
		return fmt.Errorf("boot: 容器 %q 的 init 须位于启用 pids 控制器的 guest cgroup v2 子组", r.ID)
	}
	if err := group.WriteControl(r.Kernel.SupervisorContext(), "pids.max", strconv.FormatInt(limit, 10)); err != nil {
		return fmt.Errorf("boot: 容器 %q 的 cgroup v2 %q 写入 pids.max=%d: %w", r.ID, group.Path(), limit, err)
	}
	return nil
}
