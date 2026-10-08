//go:build linux || android

package boot

import (
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// newRootMountNamespace directly exposes the supplied host root. Data writes
// reach its original inode; independent tmpfs mounts have their own lifecycle.
func (r *Runtime) newRootMountNamespace(rootFD int) (*vfs.MountNamespace, error) {
	return r.Kernel.VFS().NewMountNamespace(r.Kernel.SupervisorContext(), r.SetupCreds,
		"", gofer.Name, &vfs.MountOptions{
			// No guest task exists during namespace construction. The Gofer
			// already enforces OCI readonly on actual host operations; temporary
			// VFS writability allows upstream synthetic mountpoint fallback.
			ReadOnly: false,
			GetFilesystemOptions: vfs.GetFilesystemOptions{
				InternalMount: true, Data: goferData(rootFD),
				InternalData: gofer.InternalFilesystemOptions{GuestMetadata: r.metadata},
			},
		}, r.Kernel)
}
