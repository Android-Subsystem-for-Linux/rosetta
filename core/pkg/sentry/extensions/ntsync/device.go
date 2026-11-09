package ntsync

import (
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// Device registers /dev/ntsync in one Kernel's VFS. Each open creates a distinct
// synchronization instance; dup and fork retain the original instance.
//
// +stateify savable
type Device struct{}

var _ vfs.Device = Device{}

func (d Device) Register(vfsObj *vfs.VirtualFilesystem) error {
	major, err := vfsObj.GetDynamicCharDevMajor()
	if err != nil {
		return err
	}
	return vfsObj.RegisterDevice(vfs.CharDevice, major, 0, d, &vfs.RegisterDeviceOptions{
		GroupName: "ntsync", Pathname: "ntsync", FilePerms: 0o666,
	})
}

func (Device) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	fd := &instanceFD{}
	if err := fd.file.Init(fd, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		return nil, err
	}
	return &fd.file, nil
}
