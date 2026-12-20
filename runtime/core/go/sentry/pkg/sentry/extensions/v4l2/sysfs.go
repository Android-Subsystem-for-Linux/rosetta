//go:build linux || android

package v4l2

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

// SysfsNode describes one registered V4L2 character device node (char 81:<Minor>)
// for sysfs and /run/udev/data population.
type SysfsNode struct {
	Minor         uint32
	Name          string
	Product       string
	IsCaptureOnly bool
}

// PopulateSysfs merges every node in nodes into /sys/devices/virtual/video4linux/,
// /sys/class/video4linux/, and /sys/dev/char/81:<minor> without clobbering
// pre-existing entries in custom.
func PopulateSysfs(custom *sys.CustomSysfs, nodes []SysfsNode) {
	if custom == nil || len(nodes) == 0 {
		return
	}
	virtual := hostdev.EnsureVirtualSysfsDir(custom, "virtual")
	v4lDir := hostdev.EnsureSysfsDir(&virtual.Dirs, "video4linux")
	classDir := hostdev.EnsureSysfsDir(&custom.Class, "video4linux")
	for _, n := range nodes {
		name := n.Name
		if name == "" {
			name = fmt.Sprintf("video%d", n.Minor)
		}
		devPath := "../../devices/virtual/video4linux/" + name
		v4lDir.Dirs[name] = &sys.CustomDir{
			Files: map[string]string{
				"dev":    fmt.Sprintf("%d:%d\n", CharMajor, n.Minor),
				"name":   n.Product + "\n",
				"index":  fmt.Sprintf("%d\n", n.Minor),
				"uevent": fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=%s\n", CharMajor, n.Minor, name),
			},
			Symlinks: map[string]string{
				"subsystem": "../../../../class/video4linux",
			},
		}
		classDir.Symlinks[name] = devPath
		custom.DevChar[fmt.Sprintf("%d:%d", CharMajor, n.Minor)] = devPath
	}
}

// UdevEntries returns libudev /run/udev/data/c81:<minor> database entries for
// every node in nodes.
func UdevEntries(nodes []SysfsNode) map[string]string {
	entries := make(map[string]string, len(nodes))
	for _, n := range nodes {
		caps := ":m2m:"
		if n.IsCaptureOnly {
			caps = ":capture:"
		}
		entries[fmt.Sprintf("c%d:%d", CharMajor, n.Minor)] = fmt.Sprintf(
			"I:1000000\nE:ID_V4L_VERSION=2\nE:ID_V4L_PRODUCT=%s\nE:ID_V4L_CAPABILITIES=%s\nG:uaccess\nQ:uaccess\n",
			n.Product, caps,
		)
	}
	return entries
}
