//go:build linux || android

package boot

import (
	"fmt"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/decorfs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// newRootMountNamespace directly exposes the supplied host root. Data writes
// reach its original inode; independent tmpfs mounts have their own lifecycle.
func (r *Runtime) newRootMountNamespace(source *decorfs.PreparedMount) (*vfs.MountNamespace, error) {
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	// As in runsc, the immutable namespace root only anchors the actual root
	// mount. Connecting the decorfs root accounts for it in the mount limit.
	mns, err := fs.NewMountNamespace(ctx, r.SetupCreds, "rootfs", tmpfs.Name,
		&vfs.MountOptions{ReadOnly: true, Locked: true}, r.Kernel)
	if err != nil {
		return nil, err
	}
	defer mns.DecRef(ctx)
	mount, err := fs.MountDisconnected(ctx, r.SetupCreds, "root", decorfs.Name, &vfs.MountOptions{
		// decorfs enforces the OCI host readonly policy on the pinned source.
		// Temporary VFS writability permits synthetic mountpoint creation.
		ReadOnly: false,
		GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true, InternalData: source,
		},
	})
	if err != nil {
		return nil, fmt.Errorf("create decorfs root: %w", err)
	}
	defer mount.DecRef(ctx)
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	if err := fs.ConnectMountAt(ctx, r.SetupCreds, mount, &vfs.PathOperation{Root: root, Start: root}); err != nil {
		return nil, fmt.Errorf("connect decorfs root: %w", err)
	}
	mns.IncRef()
	return mns, nil
}
