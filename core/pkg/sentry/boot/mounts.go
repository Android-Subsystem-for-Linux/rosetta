//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"strings"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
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
	FD                  int
	IsFile              bool
	InternalDestination string // 非 OCI 项；仅由 sentry 追加。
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
	if len(sources) < needed || sources[0].IsFile {
		return nil, fmt.Errorf("boot: 根与 bind gofer 连接数不符")
	}
	for index, source := range sources {
		if index < needed && source.InternalDestination != "" ||
			index >= needed && (source.IsFile || !path.IsAbs(source.InternalDestination) || source.InternalDestination == "/") {
			return nil, fmt.Errorf("boot: 内部 gofer 挂载顺序或目标非法")
		}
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
		result = append(result, GoferMount{FD: fd, IsFile: source.IsFile,
			InternalDestination: source.InternalDestination})
	}
	return result, nil
}

func (r *Runtime) ensureMountTarget(mns *vfs.MountNamespace, destination string, file bool) error {
	if !path.IsAbs(destination) || destination == "/" {
		return fmt.Errorf("boot: 挂载目标须是根内绝对路径: %q", destination)
	}
	ctx := r.Kernel.SupervisorContext()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	if !file {
		return r.Kernel.VFS().MkdirAllAt(ctx, destination, root, r.SetupCreds,
			&vfs.MkdirOptions{Mode: 0o755}, true)
	}
	if err := r.Kernel.VFS().MkdirAllAt(ctx, path.Dir(destination), root, r.SetupCreds,
		&vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return err
	}
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(destination)}
	fd, err := r.Kernel.VFS().OpenAt(ctx, r.SetupCreds, target, &vfs.OpenOptions{
		Flags: linux.O_CREAT | linux.O_WRONLY, Mode: 0o644,
	})
	if err != nil {
		return err
	}
	fd.DecRef(ctx)
	return nil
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
	if err := r.ensureMountTarget(mns, mount.Destination, source != nil && source.IsFile); err != nil {
		return fmt.Errorf("boot: 准备挂载点 %q: %w", mount.Destination, err)
	}
	ctx := r.Kernel.SupervisorContext()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(mount.Destination)}
	options := &vfs.MountOptions{ReadOnly: readOnly(mount.Options)}
	name := ""
	if source != nil {
		if mount.Source == "" {
			return fmt.Errorf("boot: bind 挂载缺源路径")
		}
		name = gofer.Name
		options.GetFilesystemOptions = vfs.GetFilesystemOptions{
			InternalMount: true, Data: goferData(source.FD),
		}
	} else {
		var err error
		name, err = mountType(mount.Type)
		if err != nil {
			return err
		}
		options.GetFilesystemOptions.Data = mountData(mount)
	}
	if _, err := r.Kernel.VFS().MountAt(ctx, r.SetupCreds, "", target, name, options); err != nil {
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
	if err := r.checkSystemRuntimeMounts(); err != nil {
		mns.DecRef(ctx)
		closeHeld()
		return nil, nil, err
	}
	if err := r.installSystemRuntime(mns); err != nil {
		mns.DecRef(ctx)
		closeHeld()
		return nil, nil, fmt.Errorf("boot: 系统运行时: %w", err)
	}
	bindIndex := 1
	for _, mount := range r.Spec.Mounts {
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
	for _, internal := range held[bindIndex:] {
		mount := specs.Mount{Type: "bind", Destination: internal.InternalDestination, Source: "system-runtime-cache"}
		if err := r.mountOne(mns, mount, &internal); err != nil {
			mns.DecRef(ctx)
			closeHeld()
			return nil, nil, err
		}
	}
	if err := r.sealRootMount(mns); err != nil {
		mns.DecRef(ctx)
		closeHeld()
		return nil, nil, err
	}
	return mns, held, nil
}
