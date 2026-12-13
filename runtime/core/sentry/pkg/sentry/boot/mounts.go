//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"strconv"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/dev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devpts"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devtmpfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/mqfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/proc"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/ipc"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/binfmt"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/v4l2"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/vinput"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/virtgpu"
)

// containerMountContext scopes namespace-sensitive mounts (/proc, /dev/mqueue)
// to one container's PID, UTS, and IPC namespaces while keeping supervisor
// privileges for everything else.
type containerMountContext struct {
	context.Context
	pidNS *kernel.PIDNamespace
	utsNS *kernel.UTSNamespace
	ipcNS *kernel.IPCNamespace
}

func (c *containerMountContext) Value(key any) any {
	switch key {
	case kernel.CtxPIDNamespace:
		if c.pidNS != nil {
			return c.pidNS
		}
	case kernel.CtxUTSNamespace:
		if c.utsNS != nil {
			c.utsNS.IncRef()
			return c.utsNS
		}
	case ipc.CtxIPCNamespace:
		if c.ipcNS != nil {
			c.ipcNS.IncRef()
			return c.ipcNS
		}
	}
	return c.Context.Value(key)
}

func hasCgroupMount(spec *specs.Spec) bool {
	if spec == nil {
		return false
	}
	for _, mount := range spec.Mounts {
		if mount.Type == "cgroup" {
			return true
		}
	}
	return false
}

func readOnly(options []string) bool {
	value := false
	for _, option := range options {
		switch option {
		case "ro":
			value = true
		case "rw":
			value = false
		}
	}
	return value
}

func (r *Runtime) ensureMountTarget(mns *vfs.MountNamespace, destination string) error {
	if !path.IsAbs(destination) || destination == "/" {
		return fmt.Errorf("boot: 挂载目标须是根内绝对路径: %q", destination)
	}
	ctx := r.Kernel.SupervisorContext()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	return r.Kernel.VFS().MakeSyntheticMountpoint(ctx, destination, root, r.RootCreds)
}

func mountType(name string) (string, error) {
	switch name {
	case "proc":
		return proc.Name, nil
	case "sysfs":
		return sys.Name, nil
	case "tmpfs":
		return tmpfs.Name, nil
	case "devpts":
		return devpts.Name, nil
	case "devtmpfs":
		return devtmpfs.Name, nil
	case "mqueue":
		return mqfs.Name, nil
	case "cgroup2":
		return cgroup2fs.Name, nil
	default:
		return "", fmt.Errorf("boot: 不支持 OCI 挂载类型 %q", name)
	}
}

func mountData(mount specs.Mount) string {
	if mount.Type == devpts.Name {
		for index := len(mount.Options) - 1; index >= 0; index-- {
			if option := mount.Options[index]; strings.HasPrefix(option, "ptmxmode=") {
				return option
			}
		}
		return "ptmxmode=0666"
	}
	if mount.Type != "tmpfs" {
		return ""
	}
	var options []string
	for _, option := range mount.Options {
		if strings.HasPrefix(option, "size=") || strings.HasPrefix(option, "mode=") ||
			strings.HasPrefix(option, "uid=") || strings.HasPrefix(option, "gid=") {
			options = append(options, option)
		}
	}
	return strings.Join(options, ",")
}

func (r *Runtime) mountOne(ctx context.Context, mns *vfs.MountNamespace, mount specs.Mount, source *decorfs.PreparedMount) error {
	if err := r.ensureMountTarget(mns, mount.Destination); err != nil {
		return fmt.Errorf("boot: 准备挂载点 %q: %w", mount.Destination, err)
	}
	if mount.Type == "bind" && source == nil {
		return r.bindResource(mns, path.Clean(mount.Source), mount.Destination)
	}
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(mount.Destination)}
	options := &vfs.MountOptions{
		ReadOnly:             readOnly(mount.Options),
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	}
	name := ""
	switch {
	case source != nil:
		if mount.Source == "" {
			return fmt.Errorf("boot: bind 挂载缺源路径")
		}
		name = decorfs.Name
		options.GetFilesystemOptions = vfs.GetFilesystemOptions{
			InternalMount: true, InternalData: source,
		}
	case path.Clean(mount.Destination) == "/dev":
		// As in runsc, /dev is gVisor's device filesystem whatever the type:
		// runc fills the tmpfs that Docker mounts there with the devices and
		// the fd, stdin, stdout and stderr links, which this one has.
		name = dev.Name
	default:
		var err error
		name, err = mountType(mount.Type)
		if err != nil {
			return err
		}
		options.GetFilesystemOptions.Data = mountData(mount)
		if name == sys.Name {
			if custom := r.buildCustomSysfs(); custom != nil {
				options.GetFilesystemOptions.InternalData = &sys.InternalData{Custom: custom}
			}
		}
	}
	if _, err := r.Kernel.VFS().MountAt(ctx, r.RootCreds, "", target, name, options); err != nil {
		return fmt.Errorf("boot: 挂载 %s 到 %s: %w", mount.Type, mount.Destination, err)
	}
	if mount.Type == "proc" {
		binfmtTarget := &vfs.PathOperation{
			Root: root, Start: root, Path: fspath.Parse("/proc/sys/fs/binfmt_misc"),
		}
		if _, err := r.Kernel.VFS().MountAt(ctx, r.RootCreds, "", binfmtTarget, binfmt.Name,
			&vfs.MountOptions{}); err != nil {
			return fmt.Errorf("boot: 挂载 binfmt_misc: %w", err)
		}
	}
	return nil
}

func (r *Runtime) buildCustomSysfs() *sys.CustomSysfs {
	if !r.virtgpuEnabled || r.virtgpuDev == nil {
		return nil
	}
	custom := &sys.CustomSysfs{}
	r.virtgpuDev.PopulateSysfs(custom)
	vinput.PopulateSysfs(custom)
	if r.videoEnabled {
		v4l2.PopulateSysfs(custom)
	}
	return custom
}

func (r *Runtime) isResourceSource(source string) bool {
	root := r.decorfs.ResourcePath()
	clean := path.Clean(source)
	return clean == root || strings.HasPrefix(clean, root+"/")
}

func (r *Runtime) bindResource(namespace *vfs.MountNamespace, sourcePath, destination string) error {
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	sourceRoot := r.decorfs.SourceRoot(ctx)
	defer sourceRoot.DecRef(ctx)
	source, err := fs.GetDentryAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root: sourceRoot, Start: sourceRoot, Path: fspath.Parse(sourcePath),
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

// prepareMountsFor pins the root sources followed by the bind sources. Read-only
// bind sources under the resource tree stay nil and mount from sourceNamespace.
func (r *Runtime) prepareMountsFor(spec *specs.Spec, specSources Sources) ([]*decorfs.PreparedMount, error) {
	if r.decorfs == nil {
		return nil, fmt.Errorf("boot: decorfs 未初始化")
	}
	binds := 0
	for _, mount := range spec.Mounts {
		if mount.Type == "bind" {
			binds++
		}
	}
	if len(specSources.Root) == 0 || len(specSources.Binds) != binds {
		return nil, fmt.Errorf("boot: decorfs 挂载源数量不符: root=%d binds=%d want binds=%d", len(specSources.Root), len(specSources.Binds), binds)
	}
	result := make([]*decorfs.PreparedMount, 0, len(specSources.Root)+binds)
	for _, options := range specSources.Root {
		prepared, err := r.decorfs.PrepareMount(options)
		if err != nil {
			closePreparedMounts(result)
			return nil, err
		}
		result = append(result, prepared)
	}
	for _, options := range specSources.Binds {
		if r.isResourceSource(options.Source) {
			if !options.ReadOnly {
				closePreparedMounts(result)
				return nil, fmt.Errorf("boot: 运行资源挂载 %q 必须只读", options.Source)
			}
			result = append(result, nil)
			continue
		}
		prepared, err := r.decorfs.PrepareMount(options)
		if err != nil {
			closePreparedMounts(result)
			return nil, err
		}
		result = append(result, prepared)
	}
	return result, nil
}

func closePreparedMounts(sources []*decorfs.PreparedMount) {
	for _, source := range sources {
		source.Close()
	}
}

func (r *Runtime) mountRoot(id string) (*vfs.MountNamespace, error) {
	return r.mountRootFor(id, r.Spec, r.sources, r.pidNS, r.utsNS, r.ipcNS)
}

func (r *Runtime) mountRootFor(
	id string,
	spec *specs.Spec,
	specSources Sources,
	pidNS *kernel.PIDNamespace,
	utsNS *kernel.UTSNamespace,
	ipcNS *kernel.IPCNamespace,
) (*vfs.MountNamespace, error) {
	sources, err := r.prepareMountsFor(spec, specSources)
	if err != nil {
		return nil, err
	}
	ctx := &containerMountContext{
		Context: r.Kernel.SupervisorContext(),
		pidNS:   pidNS,
		utsNS:   utsNS,
		ipcNS:   ipcNS,
	}
	mns, err := r.newRootMountNamespaceFor(specSources, sources[:len(specSources.Root)])
	if err != nil {
		closePreparedMounts(sources)
		return nil, fmt.Errorf("boot: 根文件系统: %w", err)
	}
	bindIndex := len(specSources.Root)
	hasSysfs := false
	for _, mount := range spec.Mounts {
		if path.Clean(mount.Destination) == "/sys" {
			if mount.Type != "sysfs" {
				mns.DecRef(ctx)
				closePreparedMounts(sources)
				return nil, fmt.Errorf("boot: /sys must be the guest sysfs")
			}
			hasSysfs = true
		}
	}
	// A default sysfs must precede children such as /sys/fs/cgroup; mounting it
	// afterwards would hide the already assembled controller mounts.
	if !hasSysfs {
		if err := r.mountOne(ctx, mns, specs.Mount{Type: "sysfs", Destination: "/sys"}, nil); err != nil {
			mns.DecRef(ctx)
			closePreparedMounts(sources)
			return nil, err
		}
	}
	// Mount the default resource tree first so OCI mounts can overlay it.
	if err := r.mountOne(ctx, mns, specs.Mount{
		Type:        "bind",
		Source:      r.decorfs.ResourcePath(),
		Destination: assets.MountPath,
		Options:     []string{"bind", "ro"},
	}, nil); err != nil {
		mns.DecRef(ctx)
		closePreparedMounts(sources)
		return nil, fmt.Errorf("boot: runtime resources: %w", err)
	}
	for _, mount := range spec.Mounts {
		var source *decorfs.PreparedMount
		if mount.Type == "bind" {
			source = sources[bindIndex]
			bindIndex++
		}
		var mountErr error
		if mount.Type == "cgroup" {
			mountErr = r.mountCgroupsFor(mns, mount, id, spec)
		} else {
			mountErr = r.mountOne(ctx, mns, mount, source)
		}
		if mountErr != nil {
			mns.DecRef(ctx)
			closePreparedMounts(sources)
			return nil, mountErr
		}
	}
	// Mount /run/udev/data AFTER spec.Mounts so container `--tmpfs /run` cannot
	// shadow the pre-populated libudev device database entries.
	if r.virtgpuEnabled {
		if err := r.mountUdevData(ctx, mns); err != nil {
			mns.DecRef(ctx)
			closePreparedMounts(sources)
			return nil, err
		}
	}
	// As in runsc, a missing working directory is created, before the root
	// becomes read-only.
	cwd := spec.Process.Cwd
	if cwd == "" {
		cwd = "/"
	}
	root := mns.Root(ctx)
	err = r.Kernel.VFS().MkdirAllAt(ctx, cwd, root, r.RootCreds, &vfs.MkdirOptions{Mode: 0o755}, true /* mustBeDir */)
	root.DecRef(ctx)
	if err != nil {
		mns.DecRef(ctx)
		closePreparedMounts(sources)
		return nil, fmt.Errorf("boot: 创建工作目录 %q: %w", cwd, err)
	}
	if spec.Root.Readonly {
		root := mns.Root(ctx)
		err := r.Kernel.VFS().SetMountReadOnly(root.Mount(), true)
		root.DecRef(ctx)
		if err != nil {
			mns.DecRef(ctx)
			closePreparedMounts(sources)
			return nil, err
		}
	}
	return mns, nil
}

func (r *Runtime) mountUdevData(ctx context.Context, mns *vfs.MountNamespace) error {
	const udevDir = "/run/udev"
	const udevDataDir = "/run/udev/data"
	const udevTagsDir = "/run/udev/tags"
	if err := r.ensureMountTarget(mns, udevDir); err != nil {
		return fmt.Errorf("boot: 准备 udev 目录: %w", err)
	}
	vfsObj := r.Kernel.VFS()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)

	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(udevDir)}
	mnt, err := vfsObj.MountAt(ctx, r.RootCreds, "tmpfs", target, tmpfs.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true,
			Data:          "mode=0755",
		},
	})
	if err != nil {
		return fmt.Errorf("boot: 挂载 %s: %w", udevDir, err)
	}
	// libudev checks access("/run/udev/control", F_OK) before binding
	// NETLINK_KOBJECT_UEVENT group 2 (MONITOR_GROUP_UDEV).
	if err := r.writeVFSFile(ctx, root, path.Join(udevDir, "control"), ""); err != nil {
		return fmt.Errorf("boot: 写入 /run/udev/control: %w", err)
	}
	if err := vfsObj.MkdirAllAt(ctx, udevDataDir, root, r.RootCreds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return fmt.Errorf("boot: 创建 %s: %w", udevDataDir, err)
	}
	createdTags := map[string]struct{}{}
	for name, content := range udevDataEntries(r.videoEnabled) {
		if err := r.writeVFSFile(ctx, root, path.Join(udevDataDir, name), content); err != nil {
			return fmt.Errorf("boot: 写入 udev 条目 %s: %w", name, err)
		}
		// libudev tag-match enumeration (e.g. Mutter's g_udev_enumerator_add_match_tag("seat"))
		// scans /run/udev/tags/<tag>/<dev-id> and resolves each dev-id through /sys/dev/char/.
		for line := range strings.SplitSeq(content, "\n") {
			tag, ok := strings.CutPrefix(line, "G:")
			if !ok || tag == "" {
				continue
			}
			tagDir := path.Join(udevTagsDir, tag)
			if _, seen := createdTags[tag]; !seen {
				if err := vfsObj.MkdirAllAt(ctx, tagDir, root, r.RootCreds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
					return fmt.Errorf("boot: 创建 udev 标签目录 %s: %w", tagDir, err)
				}
				createdTags[tag] = struct{}{}
			}
			if err := r.writeVFSFile(ctx, root, path.Join(tagDir, name), ""); err != nil {
				return fmt.Errorf("boot: 写入 udev 标签 %s/%s: %w", tag, name, err)
			}
		}
	}
	if err := vfsObj.SetMountReadOnly(mnt, true); err != nil {
		return fmt.Errorf("boot: 只读化 %s: %w", udevDir, err)
	}
	return nil
}

func udevDataEntries(videoEnabled bool) map[string]string {
	entries := map[string]string{
		fmt.Sprintf("c%d:%d", virtgpu.CharMajor, virtgpu.CardMinor): "I:1000000\n" +
			"E:ID_SEAT=seat0\n" +
			"E:ID_FOR_SEAT=drm-platform-virtio_gpu\n" +
			"E:ID_PATH=platform-virtio_gpu\n" +
			"E:ID_PATH_TAG=platform-virtio_gpu\n" +
			"E:DEVTYPE=drm_minor\n" +
			"G:seat\nG:master-of-seat\nG:uaccess\n" +
			"Q:seat\nQ:master-of-seat\nQ:uaccess\n",
		fmt.Sprintf("c%d:%d", virtgpu.CharMajor, virtgpu.RenderMinor): "I:1000000\n" +
			"E:ID_SEAT=seat0\n" +
			"E:ID_PATH=platform-virtio_gpu\n" +
			"E:ID_PATH_TAG=platform-virtio_gpu\n" +
			"E:DEVTYPE=drm_minor\n" +
			"G:uaccess\nQ:uaccess\n",
		fmt.Sprintf("c%d:%d", vinput.CharMajor, vinput.MinorBase+vinput.DevTouch): "I:1000000\n" +
			"E:ID_INPUT=1\nE:ID_INPUT_TOUCHSCREEN=1\nE:ID_SEAT=seat0\n" +
			"G:seat\nG:uaccess\nQ:seat\nQ:uaccess\n",
		fmt.Sprintf("c%d:%d", vinput.CharMajor, vinput.MinorBase+vinput.DevKeyboard): "I:1000000\n" +
			"E:ID_INPUT=1\nE:ID_INPUT_KEYBOARD=1\nE:ID_INPUT_KEY=1\nE:ID_SEAT=seat0\n" +
			"G:seat\nG:uaccess\nQ:seat\nQ:uaccess\n",
		fmt.Sprintf("c%d:%d", vinput.CharMajor, vinput.MinorBase+vinput.DevRelMouse): "I:1000000\n" +
			"E:ID_INPUT=1\nE:ID_INPUT_MOUSE=1\nE:ID_SEAT=seat0\n" +
			"G:seat\nG:uaccess\nQ:seat\nQ:uaccess\n",
		fmt.Sprintf("c%d:%d", vinput.CharMajor, vinput.MinorBase+vinput.DevAbsMouse): "I:1000000\n" +
			"E:ID_INPUT=1\nE:ID_INPUT_MOUSE=1\nE:ID_SEAT=seat0\n" +
			"G:seat\nG:uaccess\nQ:seat\nQ:uaccess\n",
	}
	if videoEnabled {
		entries[fmt.Sprintf("c%d:%d", v4l2.CharMajor, v4l2.VideoMinor)] = "I:1000000\n" +
			"E:ID_V4L_VERSION=2\nE:ID_V4L_PRODUCT=ASL Video Decoder\n" +
			"G:uaccess\nQ:uaccess\n"
	}
	return entries
}

func (r *Runtime) writeVFSFile(ctx context.Context, root vfs.VirtualDentry, filePath, content string) error {
	pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(filePath)}
	fd, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, pop, &vfs.OpenOptions{
		Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_TRUNC,
		Mode:  0o644,
	})
	if err != nil {
		return err
	}
	defer fd.DecRef(ctx)
	_, err = fd.Write(ctx, usermem.BytesIOSequence([]byte(content)), vfs.WriteOptions{})
	return err
}

func (r *Runtime) mountCgroupsFor(mns *vfs.MountNamespace, mount specs.Mount, id string, spec *specs.Spec) (resultErr error) {
	if r.Kernel.GetCgroupMount(string(kernel.CgroupCtrls[0])) == nil {
		if err := r.initCgroups(spec); err != nil {
			return err
		}
	}
	if err := r.ensureMountTarget(mns, mount.Destination); err != nil {
		return err
	}
	ctx := r.Kernel.SupervisorContext()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	ctx = vfs.WithRoot(vfs.WithMountNamespace(ctx, mns), root)
	fs := r.Kernel.VFS()
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(mount.Destination)}
	parent, err := fs.MountAt(ctx, r.RootCreds, "cgroup", target, tmpfs.Name,
		&vfs.MountOptions{GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true}})
	if err != nil {
		return err
	}
	defer func() {
		if readOnly(mount.Options) {
			if err := fs.SetMountReadOnly(parent, true); err != nil && resultErr == nil {
				resultErr = err
			}
		}
	}()
	for _, ctrl := range kernel.CgroupCtrls {
		controller := r.Kernel.GetCgroupMount(string(ctrl))
		if controller == nil {
			return fmt.Errorf("boot: cgroup %s is not initialized", ctrl)
		}
		controllerRoot := vfs.MakeVirtualDentry(controller.Mount, controller.Root)
		source := &vfs.PathOperation{Root: controllerRoot, Start: controllerRoot, Path: fspath.Parse(id)}
		if err := fs.MkdirAt(ctx, r.RootCreds, source, &vfs.MkdirOptions{Mode: 0o755}); err != nil && !linuxerr.Equals(linuxerr.EEXIST, err) {
			return fmt.Errorf("boot: create container cgroup %s: %w", ctrl, err)
		}
		destination := path.Join(mount.Destination, string(ctrl))
		if err := r.ensureMountTarget(mns, destination); err != nil {
			return err
		}
		target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(destination)}
		if err := fs.BindAt(ctx, r.RootCreds, source, target, false); err != nil {
			return fmt.Errorf("boot: bind cgroup %s: %w", ctrl, err)
		}
	}
	return r.applyInitialCgroupControlsLocked(id, spec)
}

// applyInitialCgroupControlsLocked configures per-container controls that
// cgroupfs does not populate from root DefaultControlValues (pids.max is only
// present on child cgroups, cpuset initializes from host core count, and
// subcontainers may carry distinct CPU or memory limits).
func (r *Runtime) applyInitialCgroupControlsLocked(id string, spec *specs.Spec) error {
	if spec.Linux == nil || spec.Linux.Resources == nil {
		return nil
	}
	groupPath := "/" + id
	resources := spec.Linux.Resources
	if resources.Pids != nil && resources.Pids.Limit != nil && *resources.Pids.Limit > 0 {
		if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerPIDs), groupPath, "pids.max", strconv.FormatInt(*resources.Pids.Limit, 10)); err != nil {
			return err
		}
	}
	if cpu := resources.CPU; cpu != nil {
		if id != r.ID {
			if cpu.Shares != nil && *cpu.Shares > 0 {
				if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPU), groupPath, "cpu.shares", strconv.FormatUint(*cpu.Shares, 10)); err != nil {
					return err
				}
			}
			if cpu.Quota != nil && *cpu.Quota > 0 {
				if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPU), groupPath, "cpu.cfs_quota_us", strconv.FormatInt(*cpu.Quota, 10)); err != nil {
					return err
				}
			}
			if cpu.Period != nil && *cpu.Period > 0 {
				if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPU), groupPath, "cpu.cfs_period_us", strconv.FormatUint(*cpu.Period, 10)); err != nil {
					return err
				}
			}
		}
		if cpu.Cpus != "" {
			if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPUSet), groupPath, "cpuset.cpus", cpu.Cpus); err != nil {
				return err
			}
		}
		if cpu.Mems != "" {
			if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerCPUSet), groupPath, "cpuset.mems", cpu.Mems); err != nil {
				return err
			}
		}
	}
	if mem := resources.Memory; mem != nil && id != r.ID {
		if mem.Limit != nil && *mem.Limit > 0 {
			if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerMemory), groupPath, "memory.limit_in_bytes", strconv.FormatInt(*mem.Limit, 10)); err != nil {
				return err
			}
		}
		if mem.Reservation != nil && *mem.Reservation > 0 {
			if err := r.writeCgroupControlLocked(string(kernel.CgroupControllerMemory), groupPath, "memory.soft_limit_in_bytes", strconv.FormatInt(*mem.Reservation, 10)); err != nil {
				return err
			}
		}
	}
	return nil
}

func (r *Runtime) initialCgroups() (map[kernel.Cgroup]struct{}, error) {
	return r.initialCgroupsFor(r.ID, r.Spec)
}

func (r *Runtime) initialCgroupsFor(id string, spec *specs.Spec) (map[kernel.Cgroup]struct{}, error) {
	if !hasCgroupMount(spec) || r.Kernel.GetCgroupMount(string(kernel.CgroupCtrls[0])) == nil {
		return nil, nil
	}
	groups := make(map[kernel.Cgroup]struct{}, len(kernel.CgroupCtrls))
	for _, ctrl := range kernel.CgroupCtrls {
		group, err := r.Kernel.CgroupRegistry().FindCgroup(r.Kernel.SupervisorContext(), ctrl, "/"+id)
		if err != nil {
			return nil, fmt.Errorf("boot: find container cgroup %s: %w", ctrl, err)
		}
		groups[group] = struct{}{}
	}
	return groups, nil
}
