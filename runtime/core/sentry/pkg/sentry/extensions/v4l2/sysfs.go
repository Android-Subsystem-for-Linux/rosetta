//go:build linux || android

package v4l2

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// PopulateCharSysfs populates /sys/dev/char/81:0 inside the writable /sys/dev/char
// tmpfs before virtgpu.MountSysfs seals it read-only.
func PopulateCharSysfs(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, root vfs.VirtualDentry) error {
	devDir := fmt.Sprintf("/sys/dev/char/%d:%d", CharMajor, VideoMinor)
	if err := vfsObj.MkdirAllAt(ctx, devDir, root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return fmt.Errorf("v4l2: mkdir %s: %w", devDir, err)
	}
	if err := hostdev.WriteSysfsFile(ctx, vfsObj, creds, root, "v4l2", devDir+"/uevent",
		fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=video0\n", CharMajor, VideoMinor)); err != nil {
		return err
	}
	if err := hostdev.WriteSysfsFile(ctx, vfsObj, creds, root, "v4l2", devDir+"/name", cardName+"\n"); err != nil {
		return err
	}
	return hostdev.WriteSysfsFile(ctx, vfsObj, creds, root, "v4l2", devDir+"/dev",
		fmt.Sprintf("%d:%d\n", CharMajor, VideoMinor))
}

// MountClassSysfs mounts a read-only tmpfs over /sys/class exposing
// /sys/class/video4linux/video0 (and preserving /sys/class/power_supply).
func MountClassSysfs(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, root vfs.VirtualDentry) error {
	return hostdev.MountReadOnlyTmpfs(ctx, vfsObj, creds, root, "/sys/class", "v4l2", func() error {
		if err := vfsObj.MkdirAllAt(ctx, "/sys/class/power_supply", root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
			return fmt.Errorf("v4l2: mkdir /sys/class/power_supply: %w", err)
		}
		v4lDir := "/sys/class/video4linux/video0"
		if err := vfsObj.MkdirAllAt(ctx, v4lDir, root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
			return fmt.Errorf("v4l2: mkdir %s: %w", v4lDir, err)
		}
		if err := hostdev.WriteSysfsFile(ctx, vfsObj, creds, root, "v4l2", v4lDir+"/name", cardName+"\n"); err != nil {
			return err
		}
		if err := hostdev.WriteSysfsFile(ctx, vfsObj, creds, root, "v4l2", v4lDir+"/dev",
			fmt.Sprintf("%d:%d\n", CharMajor, VideoMinor)); err != nil {
			return err
		}
		if err := hostdev.WriteSysfsFile(ctx, vfsObj, creds, root, "v4l2", v4lDir+"/index", "0\n"); err != nil {
			return err
		}
		return hostdev.WriteSysfsFile(ctx, vfsObj, creds, root, "v4l2", v4lDir+"/uevent",
			fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=video0\n", CharMajor, VideoMinor))
	})
}
