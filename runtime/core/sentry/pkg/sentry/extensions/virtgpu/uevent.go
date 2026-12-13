//go:build linux || android

package virtgpu

import (
	"bytes"
	"encoding/binary"
	"fmt"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/socket/netlink"
)

const (
	udevMonitorMagic      = uint32(0xfeedcafe)
	udevMonitorHeaderSize = 40
	ueventGroupKernel     = uint32(1)
	ueventGroupUdev       = uint32(2)
)

func unixClose(fd int) error {
	return unix.Close(fd)
}

// PopulateSysfs registers the canonical platform DRM sysfs hierarchy inside
// gVisor's real SYSFS_MAGIC filesystem so libdrm, systemd/libudev, wlroots,
// KWin, and Mutter discover both /dev/dri/card0 and /dev/dri/renderD128 under
// the same parent device /sys/devices/platform/virtio_gpu.
func (d *Device) PopulateSysfs(custom *sys.CustomSysfs) {
	if custom.Devices == nil {
		custom.Devices = make(map[string]*sys.CustomDir)
	}
	if custom.Bus == nil {
		custom.Bus = make(map[string]*sys.CustomDir)
	}
	if custom.Class == nil {
		custom.Class = make(map[string]*sys.CustomDir)
	}
	if custom.DevChar == nil {
		custom.DevChar = make(map[string]string)
	}

	platform := custom.Devices["platform"]
	if platform == nil {
		platform = &sys.CustomDir{}
		custom.Devices["platform"] = platform
	}
	if platform.Dirs == nil {
		platform.Dirs = make(map[string]*sys.CustomDir)
	}

	cardUevent := fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=dri/card0\nDEVTYPE=drm_minor\n", CharMajor, CardMinor)
	renderUevent := fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=dri/renderD128\nDEVTYPE=drm_minor\n", CharMajor, RenderMinor)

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
							"uevent": cardUevent,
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
							"uevent": renderUevent,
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
	busPlatform := custom.Bus["platform"]
	if busPlatform == nil {
		busPlatform = &sys.CustomDir{}
		custom.Bus["platform"] = busPlatform
	}
	if busPlatform.Dirs == nil {
		busPlatform.Dirs = make(map[string]*sys.CustomDir)
	}
	busDevs := busPlatform.Dirs["devices"]
	if busDevs == nil {
		busDevs = &sys.CustomDir{}
		busPlatform.Dirs["devices"] = busDevs
	}
	if busDevs.Symlinks == nil {
		busDevs.Symlinks = make(map[string]string)
	}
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
	kernelMsg := buildKernelHotplugPayload(seqnum)
	netlink.BroadcastMulticast(ctx, netns, linux.NETLINK_KOBJECT_UEVENT, ueventGroupKernel, kernelMsg)

	udevMsg := buildUdevHotplugPayload(seqnum)
	netlink.BroadcastMulticast(ctx, netns, linux.NETLINK_KOBJECT_UEVENT, ueventGroupUdev, udevMsg)
}

func buildKernelHotplugPayload(seqnum uint64) []byte {
	var b bytes.Buffer
	writeZ := func(s string) {
		b.WriteString(s)
		b.WriteByte(0)
	}
	writeZ("change@/devices/platform/virtio_gpu/drm/card0")
	writeZ("ACTION=change")
	writeZ("DEVPATH=/devices/platform/virtio_gpu/drm/card0")
	writeZ("SUBSYSTEM=drm")
	writeZ("DEVTYPE=drm_minor")
	writeZ("DEVNAME=dri/card0")
	writeZ(fmt.Sprintf("MAJOR=%d", CharMajor))
	writeZ(fmt.Sprintf("MINOR=%d", CardMinor))
	writeZ("HOTPLUG=1")
	writeZ(fmt.Sprintf("SEQNUM=%d", seqnum))
	return b.Bytes()
}

func buildUdevHotplugPayload(seqnum uint64) []byte {
	var props bytes.Buffer
	writeZ := func(s string) {
		props.WriteString(s)
		props.WriteByte(0)
	}
	writeZ("ACTION=change")
	writeZ("DEVPATH=/devices/platform/virtio_gpu/drm/card0")
	writeZ("SUBSYSTEM=drm")
	writeZ("DEVTYPE=drm_minor")
	writeZ("DEVNAME=/dev/dri/card0")
	writeZ(fmt.Sprintf("MAJOR=%d", CharMajor))
	writeZ(fmt.Sprintf("MINOR=%d", CardMinor))
	writeZ("HOTPLUG=1")
	writeZ(fmt.Sprintf("SEQNUM=%d", seqnum))
	writeZ("USEC_INITIALIZED=1000000")
	writeZ("ID_SEAT=seat0")
	writeZ("TAGS=:seat:master-of-seat:uaccess:")
	writeZ("CURRENT_TAGS=:seat:master-of-seat:uaccess:")

	propBytes := props.Bytes()
	out := make([]byte, udevMonitorHeaderSize+len(propBytes))
	copy(out[0:8], "libudev\x00")
	binary.BigEndian.PutUint32(out[8:12], udevMonitorMagic)
	binary.LittleEndian.PutUint32(out[12:16], udevMonitorHeaderSize)
	binary.LittleEndian.PutUint32(out[16:20], udevMonitorHeaderSize)
	binary.LittleEndian.PutUint32(out[20:24], uint32(len(propBytes)))
	binary.BigEndian.PutUint32(out[24:28], murmurHash2("drm"))
	binary.BigEndian.PutUint32(out[28:32], murmurHash2("drm_minor"))
	bloom := udevTagBloom("seat", "master-of-seat", "uaccess")
	binary.BigEndian.PutUint32(out[32:36], uint32(bloom>>32))
	binary.BigEndian.PutUint32(out[36:40], uint32(bloom))
	copy(out[udevMonitorHeaderSize:], propBytes)
	return out
}

// murmurHash2 implements systemd's string_hash32 / MurmurHash2 (seed = 0,
// m = 0x5bd1e995, r = 24) used by libudev BPF socket filters.
func murmurHash2(s string) uint32 {
	const (
		m = uint32(0x5bd1e995)
		r = 24
	)
	data := []byte(s)
	h := uint32(len(data))
	for len(data) >= 4 {
		k := binary.LittleEndian.Uint32(data[:4])
		k *= m
		k ^= k >> r
		k *= m
		h *= m
		h ^= k
		data = data[4:]
	}
	switch len(data) {
	case 3:
		h ^= uint32(data[2]) << 16
		fallthrough
	case 2:
		h ^= uint32(data[1]) << 8
		fallthrough
	case 1:
		h ^= uint32(data[0])
		h *= m
	}
	h ^= h >> 13
	h *= m
	h ^= h >> 15
	return h
}

func udevTagBloom(tags ...string) uint64 {
	var bits uint64
	for _, tag := range tags {
		h := murmurHash2(tag)
		bits |= 1 << (h & 63)
		bits |= 1 << ((h >> 6) & 63)
		bits |= 1 << ((h >> 12) & 63)
		bits |= 1 << ((h >> 18) & 63)
	}
	return bits
}
