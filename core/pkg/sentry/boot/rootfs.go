//go:build linux || android

package boot

import (
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/overlay"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// newRootMountNamespace 在只读 gofer 根上叠加 tmpfs。容器写入、系统
// 运行时和自动创建的挂载点均留在 guest 内存文件系统中。
func (r *Runtime) newRootMountNamespace(rootFD int) (*vfs.MountNamespace, error) {
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	lower, err := fs.MountDisconnected(ctx, r.SetupCreds, "", gofer.Name,
		&vfs.MountOptions{ReadOnly: true, GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true, Data: goferData(rootFD),
		}})
	if err != nil {
		return nil, err
	}
	defer lower.DecRef(ctx)
	upper, err := fs.MountDisconnected(ctx, r.SetupCreds, "", tmpfs.Name,
		&vfs.MountOptions{GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true,
			InternalData:  tmpfs.FilesystemOpts{DisableDefaultSizeLimit: true},
		}})
	if err != nil {
		return nil, err
	}
	defer upper.DecRef(ctx)
	options := &vfs.MountOptions{GetFilesystemOptions: vfs.GetFilesystemOptions{
		InternalMount: true,
		InternalData: overlay.FilesystemOptions{
			UpperRoot:  vfs.MakeVirtualDentry(upper, upper.Root()),
			LowerRoots: []vfs.VirtualDentry{vfs.MakeVirtualDentry(lower, lower.Root())},
		},
	}}
	return fs.NewMountNamespace(ctx, r.SetupCreds, "", overlay.Name, options, r.Kernel)
}

func (r *Runtime) sealRootMount(namespace *vfs.MountNamespace) error {
	if !r.Spec.Root.Readonly {
		return nil
	}
	ctx := r.Kernel.SupervisorContext()
	root := namespace.Root(ctx)
	defer root.DecRef(ctx)
	return r.Kernel.VFS().SetMountReadOnly(root.Mount(), true)
}
