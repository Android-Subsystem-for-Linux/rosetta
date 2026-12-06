//go:build linux || android

package v4l2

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

// PopulateCharSysfs populates /sys/dev/char/81:0 inside the writable /sys/dev/char
// tmpfs before virtgpu.MountSysfs seals it read-only.
func PopulateCharSysfs(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, root vfs.VirtualDentry) error {
	devDir := fmt.Sprintf("/sys/dev/char/%d:%d", CharMajor, VideoMinor)
	if err := vfsObj.MkdirAllAt(ctx, devDir, root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return fmt.Errorf("v4l2: mkdir %s: %w", devDir, err)
	}
	if err := writeSysfsFile(ctx, vfsObj, creds, root, devDir+"/uevent",
		fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=video0\n", CharMajor, VideoMinor)); err != nil {
		return err
	}
	if err := writeSysfsFile(ctx, vfsObj, creds, root, devDir+"/name", cardName+"\n"); err != nil {
		return err
	}
	return writeSysfsFile(ctx, vfsObj, creds, root, devDir+"/dev",
		fmt.Sprintf("%d:%d\n", CharMajor, VideoMinor))
}

// MountClassSysfs mounts a read-only tmpfs over /sys/class exposing
// /sys/class/video4linux/video0 (and preserving /sys/class/power_supply).
func MountClassSysfs(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, root vfs.VirtualDentry) error {
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/sys/class")}
	mnt, err := vfsObj.MountAt(ctx, creds, "tmpfs", target, tmpfs.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	})
	if err != nil {
		return fmt.Errorf("v4l2: mount /sys/class: %w", err)
	}
	if err := vfsObj.MkdirAllAt(ctx, "/sys/class/power_supply", root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return fmt.Errorf("v4l2: mkdir /sys/class/power_supply: %w", err)
	}
	v4lDir := "/sys/class/video4linux/video0"
	if err := vfsObj.MkdirAllAt(ctx, v4lDir, root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return fmt.Errorf("v4l2: mkdir %s: %w", v4lDir, err)
	}
	if err := writeSysfsFile(ctx, vfsObj, creds, root, v4lDir+"/name", cardName+"\n"); err != nil {
		return err
	}
	if err := writeSysfsFile(ctx, vfsObj, creds, root, v4lDir+"/dev",
		fmt.Sprintf("%d:%d\n", CharMajor, VideoMinor)); err != nil {
		return err
	}
	if err := writeSysfsFile(ctx, vfsObj, creds, root, v4lDir+"/index", "0\n"); err != nil {
		return err
	}
	if err := writeSysfsFile(ctx, vfsObj, creds, root, v4lDir+"/uevent",
		fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=video0\n", CharMajor, VideoMinor)); err != nil {
		return err
	}
	return vfsObj.SetMountReadOnly(mnt, true)
}

func writeSysfsFile(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, root vfs.VirtualDentry, filePath, content string) error {
	pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(filePath)}
	fd, err := vfsObj.OpenAt(ctx, creds, pop, &vfs.OpenOptions{
		Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_TRUNC,
		Mode:  0o444,
	})
	if err != nil {
		return fmt.Errorf("v4l2: create %s: %w", filePath, err)
	}
	defer fd.DecRef(ctx)
	n, err := fd.Write(ctx, usermem.BytesIOSequence([]byte(content)), vfs.WriteOptions{})
	if err != nil {
		return fmt.Errorf("v4l2: write %s: %w", filePath, err)
	}
	if n != int64(len(content)) {
		return fmt.Errorf("v4l2: short write %s (%d/%d)", filePath, n, len(content))
	}
	return nil
}
