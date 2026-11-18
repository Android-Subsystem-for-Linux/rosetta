//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"strings"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	cgroup2fs "gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devpts"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devtmpfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/mqfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/proc"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/binfmt"
)

// MountOptionsForSpec converts OCI root and bind sources into decorfs inputs.
func MountOptionsForSpec(spec *specs.Spec) ([]decorfs.MountOptions, error) {
	if spec == nil || spec.Root == nil || !path.IsAbs(spec.Root.Path) {
		return nil, fmt.Errorf("boot: OCI root path must be absolute")
	}
	result := []decorfs.MountOptions{{
		Source: spec.Root.Path, ReadOnly: spec.Root.Readonly, RequireDirectory: true,
		HostUDS:  spec.Annotations["dev.gvisor.flag.host-uds"],
		HostFIFO: spec.Annotations["dev.gvisor.flag.host-fifo"],
	}}
	for _, mount := range spec.Mounts {
		if mount.Type != "bind" {
			continue
		}
		if !path.IsAbs(mount.Source) {
			return nil, fmt.Errorf("boot: bind source must be absolute: %q", mount.Source)
		}
		result = append(result, decorfs.MountOptions{
			Source: mount.Source, ReadOnly: readOnly(mount.Options),
			HostUDS:  spec.Annotations["dev.gvisor.flag.host-uds"],
			HostFIFO: spec.Annotations["dev.gvisor.flag.host-fifo"],
		})
	}
	return result, nil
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

func (r *Runtime) mountOne(mns *vfs.MountNamespace, mount specs.Mount, source *decorfs.PreparedMount) error {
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
		name = decorfs.Name
		options.GetFilesystemOptions = vfs.GetFilesystemOptions{
			InternalMount: true, InternalData: source,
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
		staged, err := fs.MountDisconnected(ctx, r.SetupCreds, "", name, options)
		if err != nil {
			return err
		}
		defer staged.DecRef(ctx)
		if err := r.prepareSystemRuntimeMountpoint(vfs.MakeVirtualDentry(staged, staged.Root())); err != nil {
			return fmt.Errorf("boot: sysfs runtime mountpoint: %w", err)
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

func (r *Runtime) prepareMounts() ([]*decorfs.PreparedMount, error) {
	if r.decorfs == nil {
		return nil, fmt.Errorf("boot: decorfs 未初始化")
	}
	needed := 1
	for _, mount := range r.Spec.Mounts {
		if mount.Type == "bind" {
			needed++
		}
	}
	if len(r.mountOptions) != needed {
		return nil, fmt.Errorf("boot: decorfs 挂载源数量不符: got=%d want=%d", len(r.mountOptions), needed)
	}
	result := make([]*decorfs.PreparedMount, 0, needed)
	for _, options := range r.mountOptions {
		prepared, err := r.decorfs.PrepareMount(options)
		if err != nil {
			for _, held := range result {
				held.Close()
			}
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
	sources, err := r.prepareMounts()
	if err != nil {
		return nil, err
	}
	ctx := r.Kernel.SupervisorContext()
	mns, err := r.newRootMountNamespace(sources[0])
	if err != nil {
		closePreparedMounts(sources)
		return nil, fmt.Errorf("boot: 根文件系统: %w", err)
	}
	bindIndex := 1
	hasSysfs := false
	for _, mount := range r.Spec.Mounts {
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
		if err := r.mountOne(mns, specs.Mount{Type: "sysfs", Destination: "/sys"}, nil); err != nil {
			mns.DecRef(ctx)
			closePreparedMounts(sources)
			return nil, err
		}
	}
	for _, mount := range r.Spec.Mounts {
		var source *decorfs.PreparedMount
		if mount.Type == "bind" {
			source = sources[bindIndex]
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
			closePreparedMounts(sources)
			return nil, mountErr
		}
	}
	if err := r.installSystemRuntime(mns); err != nil {
		mns.DecRef(ctx)
		closePreparedMounts(sources)
		return nil, fmt.Errorf("boot: runtime resources: %w", err)
	}
	if r.Spec.Root.Readonly {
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
