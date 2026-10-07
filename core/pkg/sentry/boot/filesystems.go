//go:build linux || android

package boot

import (
	"fmt"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/binfmt"
	"gvisor.dev/gvisor/pkg/sentry/devices/memdev"
	"gvisor.dev/gvisor/pkg/sentry/devices/ttydev"
	"gvisor.dev/gvisor/pkg/sentry/devices/tundev"
	cgroup2fs "gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroup2fs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/cgroupfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/dev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devpts"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/devtmpfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/fuse"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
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

func registerFilesystems(k *kernel.Kernel, owner *auth.Credentials) (*binfmt.Registry, error) {
	vfsObj := k.VFS()
	userMount := &vfs.RegisterFilesystemTypeOptions{AllowUserMount: true, AllowUserList: true}
	vfsObj.MustRegisterFilesystemType(cgroupfs.Name, &cgroupfs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(cgroup2fs.Name, &cgroup2fs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(devpts.Name, &devpts.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(dev.Name, &dev.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	vfsObj.MustRegisterFilesystemType(devtmpfs.Name, &devtmpfs.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(fuse.Name, &fuse.FilesystemType{}, userMount)
	vfsObj.MustRegisterFilesystemType(gofer.Name, &gofer.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{AllowUserList: true})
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
