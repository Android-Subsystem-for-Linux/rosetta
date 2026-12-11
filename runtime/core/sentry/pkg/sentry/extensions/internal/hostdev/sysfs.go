//go:build linux || android

package hostdev

import (
	"fmt"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

// MountReadOnlyTmpfs mounts an internal tmpfs at targetPath, runs populate,
// and seals the mount read-only.
func MountReadOnlyTmpfs(
	ctx context.Context,
	vfsObj *vfs.VirtualFilesystem,
	creds *auth.Credentials,
	root vfs.VirtualDentry,
	targetPath string,
	prefix string,
	populate func() error,
) error {
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(targetPath)}
	mnt, err := vfsObj.MountAt(ctx, creds, "tmpfs", target, tmpfs.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	})
	if err != nil {
		return fmt.Errorf("%s: mount %s: %w", prefix, targetPath, err)
	}
	if err := populate(); err != nil {
		return err
	}
	return vfsObj.SetMountReadOnly(mnt, true)
}

// WriteSysfsFile creates and writes a read-only (0444) sysfs attribute file.
func WriteSysfsFile(
	ctx context.Context,
	vfsObj *vfs.VirtualFilesystem,
	creds *auth.Credentials,
	root vfs.VirtualDentry,
	prefix string,
	filePath string,
	content string,
) error {
	pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(filePath)}
	fd, err := vfsObj.OpenAt(ctx, creds, pop, &vfs.OpenOptions{
		Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_TRUNC,
		Mode:  0o444,
	})
	if err != nil {
		return fmt.Errorf("%s: create %s: %w", prefix, filePath, err)
	}
	defer fd.DecRef(ctx)
	n, err := fd.Write(ctx, usermem.BytesIOSequence([]byte(content)), vfs.WriteOptions{})
	if err != nil {
		return fmt.Errorf("%s: write %s: %w", prefix, filePath, err)
	}
	if n != int64(len(content)) {
		return fmt.Errorf("%s: short write %s (%d/%d)", prefix, filePath, n, len(content))
	}
	return nil
}
