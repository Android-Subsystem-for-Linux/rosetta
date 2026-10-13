//go:build linux || android

package boot

import (
	"fmt"

	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// newRootMountNamespace directly exposes the supplied host root. Data writes
// reach its original inode; independent tmpfs mounts have their own lifecycle.
func (r *Runtime) newRootMountNamespace(rootFD int) (*vfs.MountNamespace, error) {
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	data, err := r.goferData(rootFD)
	if err != nil {
		return nil, err
	}
	// As in runsc, the immutable namespace root only anchors the actual root
	// mount. Connecting the Gofer root accounts for it in the mount limit.
	mns, err := fs.NewMountNamespace(ctx, r.SetupCreds, "rootfs", tmpfs.Name,
		&vfs.MountOptions{ReadOnly: true, Locked: true}, r.Kernel)
	if err != nil {
		return nil, err
	}
	defer mns.DecRef(ctx)
	mount, err := fs.MountDisconnected(ctx, r.SetupCreds,
		"root", gofer.Name, &vfs.MountOptions{
			// No guest task exists during namespace construction. The Gofer
			// already enforces OCI readonly on actual host operations; temporary
			// VFS writability allows upstream synthetic mountpoint fallback.
			ReadOnly: false,
			GetFilesystemOptions: vfs.GetFilesystemOptions{
				InternalMount: true, Data: data,
				InternalData: gofer.InternalFilesystemOptions{FileBackend: r.fileBackend, HostReadonly: r.Spec.Root.Readonly},
			},
		})
	if err != nil {
		return nil, fmt.Errorf("create Gofer root: %w", err)
	}
	defer mount.DecRef(ctx)
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	if err := fs.ConnectMountAt(ctx, r.SetupCreds, mount, &vfs.PathOperation{Root: root, Start: root}); err != nil {
		return nil, fmt.Errorf("connect Gofer root: %w", err)
	}
	mns.IncRef()
	return mns, nil
}
