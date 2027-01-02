//go:build linux || android

package boot

import (
	"errors"
	"fmt"
	"path"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/binfmt"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/log"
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

func (r *Runtime) mountOne(ctx context.Context, mns *vfs.MountNamespace, mount specs.Mount, source *decorfs.PreparedMount, ipcTargetMount *vfs.MountNamespace) error {
	if err := r.ensureMountTarget(mns, mount.Destination); err != nil {
		return fmt.Errorf("boot: 准备挂载点 %q: %w", mount.Destination, err)
	}
	if mount.Type == "bind" && source == nil {
		return r.bindResourceLocked(mns, path.Clean(mount.Source), mount.Destination)
	}
	if ipcTargetMount != nil && mount.Type == "tmpfs" && path.Clean(mount.Destination) == "/dev/shm" {
		return r.connectSharedShm(ctx, mns, ipcTargetMount, mount)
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
			if custom := r.devices.buildCustomSysfs(); custom != nil {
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

func (r *Runtime) connectSharedShm(
	ctx context.Context,
	mns, donorMNS *vfs.MountNamespace,
	mount specs.Mount,
) error {
	vfsObj := r.Kernel.VFS()
	donorRoot := donorMNS.Root(ctx)
	defer donorRoot.DecRef(ctx)
	donorVD, err := vfsObj.GetDentryAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:  donorRoot,
		Start: donorRoot,
		Path:  fspath.Parse("/dev/shm"),
	}, &vfs.GetDentryOptions{})
	if err != nil {
		return fmt.Errorf("boot: 查找共享 IPC 容器的 /dev/shm: %w", err)
	}
	defer donorVD.DecRef(ctx)
	if fsName := donorVD.Mount().Filesystem().FilesystemType().Name(); fsName != tmpfs.Name {
		return fmt.Errorf("boot: 共享 IPC 容器的 /dev/shm 文件系统为 %q，非 tmpfs", fsName)
	}
	nsRoot := mns.Root(ctx)
	defer nsRoot.DecRef(ctx)
	mnt := vfsObj.NewDisconnectedMount(donorVD.Mount().Filesystem(), donorVD.Dentry(), &vfs.MountOptions{
		ReadOnly: readOnly(mount.Options),
	})
	defer mnt.DecRef(ctx)
	if err := vfsObj.ConnectMountAt(ctx, r.RootCreds, mnt, &vfs.PathOperation{
		Root:  nsRoot,
		Start: nsRoot,
		Path:  fspath.Parse(mount.Destination),
	}); err != nil {
		return fmt.Errorf("boot: 接入共享 /dev/shm: %w", err)
	}
	return nil
}

// prepareMountsFor pins the root sources followed by the bind sources. Read-only
// bind sources under the resource tree stay nil and mount from core.erofs.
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
	return r.mountRootFor(id, r.Spec, r.sources, r.pidNS, r.utsNS, r.ipcNS, nil)
}

func (r *Runtime) mountRootFor(
	id string,
	spec *specs.Spec,
	specSources Sources,
	pidNS *kernel.PIDNamespace,
	utsNS *kernel.UTSNamespace,
	ipcNS *kernel.IPCNamespace,
	ipcTargetMount *vfs.MountNamespace,
) (*vfs.MountNamespace, error) {
	caCertsOn, err := caCertsEnabled(spec)
	if err != nil {
		return nil, err
	}
	if caCertsOn {
		for _, mount := range spec.Mounts {
			if pathOverlaps(path.Clean(mount.Destination), mountspec.SSLRunMount) {
				return nil, fmt.Errorf("boot: %s 启用时不允许 OCI 挂载覆盖 %q", mountspec.CACertsAnnotation, mount.Destination)
			}
		}
	}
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
		if err := r.mountOne(ctx, mns, specs.Mount{Type: "sysfs", Destination: "/sys"}, nil, nil); err != nil {
			mns.DecRef(ctx)
			closePreparedMounts(sources)
			return nil, err
		}
	}
	// Mount the /mnt/asl tmpfs skeleton and EROFS sub-mounts first so OCI
	// mounts can populate /mnt/asl/run/* before /mnt/asl is sealed read-only.
	aslRootMnt, err := r.mountResourceSkeletonLocked(ctx, mns, spec, spec == r.Spec)
	if err != nil {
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
			mountErr = r.mountOne(ctx, mns, mount, source, ipcTargetMount)
		}
		if mountErr != nil {
			mns.DecRef(ctx)
			closePreparedMounts(sources)
			return nil, mountErr
		}
	}
	if err := r.Kernel.VFS().SetMountReadOnly(aslRootMnt, true); err != nil {
		mns.DecRef(ctx)
		closePreparedMounts(sources)
		return nil, fmt.Errorf("boot: 只读化 %s: %w", mountspec.MountPath, err)
	}
	// Mount /run/udev/data AFTER spec.Mounts so container `--tmpfs /run` cannot
	// shadow the pre-populated libudev device database entries. When only passive
	// power_supply requests /run/udev and the container mounted /run read-only,
	// warn and continue rather than failing container boot.
	if r.devices.requiresUdev() || r.devices.hasOptionalPowerUdev() {
		if err := r.mountUdevData(ctx, mns); err != nil {
			if r.devices.requiresUdev() || !isOptionalUdevMountError(err) {
				mns.DecRef(ctx)
				closePreparedMounts(sources)
				return nil, err
			}
			log.Warningf("boot: 跳过可选电源 /run/udev 挂载: %v", err)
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

func pathOverlaps(a, b string) bool {
	return a == b || strings.HasPrefix(a, b+"/") || strings.HasPrefix(b, a+"/")
}

func isOptionalUdevMountError(err error) bool {
	return errors.Is(err, linuxerr.EROFS) ||
		errors.Is(err, linuxerr.EACCES) ||
		errors.Is(err, linuxerr.EPERM)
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
	if err := r.writeVFSFile(ctx, root, path.Join(udevDir, "control"), "", 0o644); err != nil {
		return fmt.Errorf("boot: 写入 /run/udev/control: %w", err)
	}
	if err := vfsObj.MkdirAllAt(ctx, udevDataDir, root, r.RootCreds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return fmt.Errorf("boot: 创建 %s: %w", udevDataDir, err)
	}
	createdTags := map[string]struct{}{}
	for name, content := range r.devices.udevEntries() {
		if err := r.writeVFSFile(ctx, root, path.Join(udevDataDir, name), content, 0o644); err != nil {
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
			if err := r.writeVFSFile(ctx, root, path.Join(tagDir, name), "", 0o644); err != nil {
				return fmt.Errorf("boot: 写入 udev 标签 %s/%s: %w", tag, name, err)
			}
		}
	}
	if err := vfsObj.SetMountReadOnly(mnt, true); err != nil {
		return fmt.Errorf("boot: 只读化 %s: %w", udevDir, err)
	}
	return nil
}

func (r *Runtime) writeVFSFile(ctx context.Context, root vfs.VirtualDentry, filePath, content string, mode linux.FileMode) error {
	pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(filePath)}
	fd, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, pop, &vfs.OpenOptions{
		Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_TRUNC,
		Mode:  mode,
	})
	if err != nil {
		return err
	}
	defer fd.DecRef(ctx)
	_, err = fd.Write(ctx, usermem.BytesIOSequence([]byte(content)), vfs.WriteOptions{})
	return err
}
