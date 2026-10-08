//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"strings"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fspath"
	cgroup2fs "gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devpts"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devtmpfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/mqfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/proc"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/binfmt"
)

// GoferMount 是与根和每个 OCI bind 项一一对应的连接。
// IsFile 决定目标挂载点应创建为目录还是普通文件。
type GoferMount struct {
	FD     int
	IsFile bool
}

func goferData(fd int) string { return fmt.Sprintf("trans=fd,rfdno=%d,wfdno=%d", fd, fd) }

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
		options.GetFilesystemOptions = vfs.GetFilesystemOptions{
			InternalMount: true, Data: goferData(source.FD),
			InternalData: gofer.InternalFilesystemOptions{GuestMetadata: r.metadata},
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

func (r *Runtime) mountRoot(sources []GoferMount) (*vfs.MountNamespace, []GoferMount, error) {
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
		var source *GoferMount
		if mount.Type == "bind" {
			source = &held[bindIndex]
			bindIndex++
		}
		if err := r.mountOne(mns, mount, source); err != nil {
			mns.DecRef(ctx)
			closeHeld()
			return nil, nil, err
		}
	}
	if !hasSysfs {
		if err := r.mountOne(mns, specs.Mount{Type: "sysfs", Destination: "/sys"}, nil); err != nil {
			mns.DecRef(ctx)
			closeHeld()
			return nil, nil, err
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
