//go:build linux || android

package virtgpu

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/inet"
)

func unixClose(fd int) error {
	return unix.Close(fd)
}

// PopulateSysfs registers the canonical platform DRM sysfs hierarchy inside
// gVisor's real SYSFS_MAGIC filesystem so libdrm, systemd/libudev, wlroots,
// KWin, and Mutter discover both /dev/dri/card0 and /dev/dri/renderD128 under
// the same parent device /sys/devices/platform/virtio_gpu.
func (d *Device) PopulateSysfs(custom *sys.CustomSysfs) {
	platform := hostdev.EnsureVirtualSysfsDir(custom, "platform")

	kms := d.kms
	connectorDir := &sys.CustomDir{
		Files: map[string]string{
			"status": "connected\n",
			"dpms":   "On\n",
		},
		Dynamic: map[string]sys.DynamicContent{
			"enabled": kms.sysfsEnabled,
			"modes":   kms.sysfsModes,
			"edid":    kms.sysfsEDID,
		},
		Symlinks: map[string]string{
			"device":    "../../card0",
			"subsystem": "../../../../../class/drm",
		},
	}

	platform.Dirs["virtio_gpu"] = &sys.CustomDir{
		Files: map[string]string{
			"uevent":   "DRIVER=virtio_gpu\nMODALIAS=platform:virtio_gpu\n",
			"modalias": "platform:virtio_gpu\n",
		},
		Symlinks: map[string]string{
			"subsystem": "../../../bus/platform",
		},
		Dirs: map[string]*sys.CustomDir{
			"drm": {
				Dirs: map[string]*sys.CustomDir{
					"card0": {
						Files: map[string]string{
							"dev":    fmt.Sprintf("%d:%d\n", CharMajor, CardMinor),
							"uevent": fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=dri/card0\nDEVTYPE=drm_minor\n", CharMajor, CardMinor),
						},
						Symlinks: map[string]string{
							"subsystem": "../../../../class/drm",
							"device":    "../../../virtio_gpu",
						},
						Dirs: map[string]*sys.CustomDir{
							"card0-DSI-1": connectorDir,
						},
					},
					"renderD128": {
						Files: map[string]string{
							"dev":    fmt.Sprintf("%d:%d\n", CharMajor, RenderMinor),
							"uevent": fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=dri/renderD128\nDEVTYPE=drm_minor\n", CharMajor, RenderMinor),
						},
						Symlinks: map[string]string{
							"subsystem": "../../../../class/drm",
							"device":    "../../../virtio_gpu",
						},
					},
				},
			},
		},
	}

	// /sys/bus/platform/devices/virtio_gpu -> ../../../devices/platform/virtio_gpu
	busDevs := hostdev.EnsureSysfsDir(&custom.Bus, "platform", "devices")
	busDevs.Symlinks["virtio_gpu"] = "../../../devices/platform/virtio_gpu"

	// /sys/class/drm/*
	custom.Class["drm"] = &sys.CustomDir{
		Files: map[string]string{
			"version": "drm 1.1.0 20060810\n",
		},
		Symlinks: map[string]string{
			"card0":       "../../devices/platform/virtio_gpu/drm/card0",
			"card0-DSI-1": "../../devices/platform/virtio_gpu/drm/card0/card0-DSI-1",
			"renderD128":  "../../devices/platform/virtio_gpu/drm/renderD128",
		},
	}

	// /sys/dev/char/{226:0,226:128}
	custom.DevChar[fmt.Sprintf("%d:%d", CharMajor, CardMinor)] = "../../devices/platform/virtio_gpu/drm/card0"
	custom.DevChar[fmt.Sprintf("%d:%d", CharMajor, RenderMinor)] = "../../devices/platform/virtio_gpu/drm/renderD128"
}

// broadcastHotplugUevent delivers a DRM hotplug change uevent to both
// NETLINK_KOBJECT_UEVENT group 1 (kernel ASCII format) and group 2 (libudev
// 40-byte binary header + MurmurHash2 subsystem/devtype/tag bloom hashes).
func broadcastHotplugUevent(ctx context.Context, netns *inet.Namespace, seqnum uint64) {
	hostdev.BroadcastUevent(ctx, netns, hostdev.UeventSpec{
		Action:        "change",
		DevPath:       "/devices/platform/virtio_gpu/drm/card0",
		Subsystem:     "drm",
		DevType:       "drm_minor",
		KernelDevName: "dri/card0",
		UdevDevName:   "/dev/dri/card0",
		Major:         CharMajor,
		Minor:         CardMinor,
		HasDevNumbers: true,
		Seqnum:        seqnum,
		Extra:         [][2]string{{"HOTPLUG", "1"}},
		UdevExtra:     [][2]string{{"ID_SEAT", "seat0"}},
		Tags:          []string{"seat", "master-of-seat", "uaccess"},
	})
}
