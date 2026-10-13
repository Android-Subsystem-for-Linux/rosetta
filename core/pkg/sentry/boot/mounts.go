//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"strings"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	cgroup2fs "gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devpts"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devtmpfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/mqfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/proc"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/runsc/config"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/binfmt"
)

// GoferMount 是与根和每个 OCI bind 项一一对应的连接。
// IsFile 决定目标挂载点应创建为目录还是普通文件。
type GoferMount struct {
	FD     int
	IsFile bool
}

func (r *Runtime) goferData(fd int) (string, error) {
	var fifo config.HostFifo
	if err := fifo.Set(r.Spec.Annotations["dev.gvisor.flag.host-fifo"]); err != nil {
		return "", err
	}
	data := fmt.Sprintf("trans=fd,rfdno=%d,wfdno=%d,directfs,cache=remote_revalidating", fd, fd)
	if !fifo.AllowOpen() {
		data += ",disable_fifo_open"
	}
	return data, nil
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

func (r *Runtime) duplicateGoferMounts(sources []GoferMount) ([]GoferMount, error) {
	needed := 1
	for _, mount := range r.Spec.Mounts {
		if mount.Type == "bind" {
			needed++
		}
	}
	if len(sources) != needed || sources[0].IsFile {
		return nil, fmt.Errorf("boot: 根与 bind gofer 连接数不符")
	}
	result := make([]GoferMount, 0, len(sources))
	for _, source := range sources {
		fd, err := unix.Dup(source.FD)
		if err != nil {
			for _, held := range result {
				_ = unix.Close(held.FD)
			}
			return nil, err
		}
		result = append(result, GoferMount{FD: fd, IsFile: source.IsFile})
	}
	return result, nil
}

func (r *Runtime) ensureMountTarget(mns *vfs.MountNamespace, destination string) error {
	if !path.IsAbs(destination) || destination == "/" {
		return fmt.Errorf("boot: 挂载目标须是根内绝对路径: %q", destination)
	}
	ctx := r.Kernel.SupervisorContext()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	return r.Kernel.VFS().MakeSyntheticMountpoint(ctx, destination, root, r.SetupCreds)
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

func (r *Runtime) mountOne(mns *vfs.MountNamespace, mount specs.Mount, source *GoferMount) error {
	if err := r.ensureMountTarget(mns, mount.Destination); err != nil {
		return fmt.Errorf("boot: 准备挂载点 %q: %w", mount.Destination, err)
	}
	ctx := r.Kernel.SupervisorContext()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(mount.Destination)}
	options := &vfs.MountOptions{
		ReadOnly:             readOnly(mount.Options),
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	}
	name := ""
	if source != nil {
		if mount.Source == "" {
			return fmt.Errorf("boot: bind 挂载缺源路径")
		}
		name = gofer.Name
		data, err := r.goferData(source.FD)
		if err != nil {
			return err
		}
		options.GetFilesystemOptions = vfs.GetFilesystemOptions{
			InternalMount: true, Data: data,
			InternalData: gofer.InternalFilesystemOptions{FileBackend: r.fileBackend, HostReadonly: readOnly(mount.Options)},
		}
	} else {
		var err error
		name, err = mountType(mount.Type)
		if err != nil {
			return err
		}
		options.GetFilesystemOptions.Data = mountData(mount)
	}
	fs := r.Kernel.VFS()
	if name == sys.Name && path.Clean(mount.Destination) == "/sys" {
		readonly := options.ReadOnly
		options.ReadOnly = false // No guest runs while the sysfs tree is assembled.
		staged, err := fs.MountDisconnected(ctx, r.SetupCreds, "", name, options)
		if err != nil {
			return err
		}
		defer staged.DecRef(ctx)
		if err := r.prepareSystemRuntimeMountpoint(vfs.MakeVirtualDentry(staged, staged.Root())); err != nil {
			return fmt.Errorf("boot: sysfs runtime mountpoint: %w", err)
		}
		if err := fs.SetMountReadOnly(staged, readonly); err != nil {
			return err
		}
		if err := fs.ConnectMountAt(ctx, r.SetupCreds, staged, target); err != nil {
			return err
		}
	} else if _, err := fs.MountAt(ctx, r.SetupCreds, "", target, name, options); err != nil {
		return fmt.Errorf("boot: 挂载 %s 到 %s: %w", mount.Type, mount.Destination, err)
	}
	if mount.Type == "proc" {
		binfmtTarget := &vfs.PathOperation{
			Root: root, Start: root, Path: fspath.Parse("/proc/sys/fs/binfmt_misc"),
		}
		if _, err := r.Kernel.VFS().MountAt(ctx, r.SetupCreds, "", binfmtTarget, binfmt.Name,
			&vfs.MountOptions{}); err != nil {
			return fmt.Errorf("boot: 挂载 binfmt_misc: %w", err)
		}
	}
	return nil
}

func (r *Runtime) mountRoot(id string, sources []GoferMount) (*vfs.MountNamespace, []GoferMount, error) {
	held, err := r.duplicateGoferMounts(sources)
	if err != nil {
		return nil, nil, err
	}
	closeHeld := func() {
		for _, source := range held {
			_ = unix.Close(source.FD)
		}
	}
	ctx := r.Kernel.SupervisorContext()
	mns, err := r.newRootMountNamespace(held[0].FD)
	if err != nil {
		closeHeld()
		return nil, nil, fmt.Errorf("boot: 根文件系统: %w", err)
	}
	bindIndex := 1
	hasSysfs := false
	for _, mount := range r.Spec.Mounts {
		if path.Clean(mount.Destination) == "/sys" {
			if mount.Type != "sysfs" {
				mns.DecRef(ctx)
				closeHeld()
				return nil, nil, fmt.Errorf("boot: /sys must be the guest sysfs")
			}
			hasSysfs = true
		}
	}
	// A default sysfs must precede children such as /sys/fs/cgroup; mounting it
	// afterwards would hide the already assembled controller mounts.
	if !hasSysfs {
		if err := r.mountOne(mns, specs.Mount{Type: "sysfs", Destination: "/sys"}, nil); err != nil {
			mns.DecRef(ctx)
			closeHeld()
			return nil, nil, err
		}
	}
	for _, mount := range r.Spec.Mounts {
		var source *GoferMount
		if mount.Type == "bind" {
			source = &held[bindIndex]
			bindIndex++
		}
		var mountErr error
		if mount.Type == "cgroup" {
			mountErr = r.mountCgroups(mns, mount, id)
		} else {
			mountErr = r.mountOne(mns, mount, source)
		}
		if mountErr != nil {
			mns.DecRef(ctx)
			closeHeld()
			return nil, nil, mountErr
		}
	}
	if err := r.installSystemRuntime(mns); err != nil {
		mns.DecRef(ctx)
		closeHeld()
		return nil, nil, fmt.Errorf("boot: runtime resources: %w", err)
	}
	if r.Spec.Root.Readonly {
		root := mns.Root(ctx)
		err := r.Kernel.VFS().SetMountReadOnly(root.Mount(), true)
		root.DecRef(ctx)
		if err != nil {
			mns.DecRef(ctx)
			closeHeld()
			return nil, nil, err
		}
	}

	return mns, held, nil
}

func (r *Runtime) mountCgroups(mns *vfs.MountNamespace, mount specs.Mount, id string) (resultErr error) {
	if err := r.ensureMountTarget(mns, mount.Destination); err != nil {
		return err
	}
	ctx := r.Kernel.SupervisorContext()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	ctx = vfs.WithRoot(vfs.WithMountNamespace(ctx, mns), root)
	fs := r.Kernel.VFS()
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(mount.Destination)}
	parent, err := fs.MountAt(ctx, r.SetupCreds, "cgroup", target, tmpfs.Name,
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
		if err := fs.MkdirAt(ctx, r.SetupCreds, source, &vfs.MkdirOptions{Mode: 0o755}); err != nil && !linuxerr.Equals(linuxerr.EEXIST, err) {
			return fmt.Errorf("boot: create container cgroup %s: %w", ctrl, err)
		}
		destination := path.Join(mount.Destination, string(ctrl))
		if err := r.ensureMountTarget(mns, destination); err != nil {
			return err
		}
		target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(destination)}
		if err := fs.BindAt(ctx, r.SetupCreds, source, target, false); err != nil {
			return fmt.Errorf("boot: bind cgroup %s: %w", ctrl, err)
		}
	}
	return nil
}

func (r *Runtime) initialCgroups() (map[kernel.Cgroup]struct{}, error) {
	if r.Kernel.GetCgroupMount(string(kernel.CgroupCtrls[0])) == nil {
		return nil, nil
	}
	groups := make(map[kernel.Cgroup]struct{}, len(kernel.CgroupCtrls))
	for _, ctrl := range kernel.CgroupCtrls {
		group, err := r.Kernel.CgroupRegistry().FindCgroup(r.Kernel.SupervisorContext(), ctrl, "/"+r.ID)
		if err != nil {
			return nil, fmt.Errorf("boot: find container cgroup %s: %w", ctrl, err)
		}
		groups[group] = struct{}{}
	}
	return groups, nil
}
