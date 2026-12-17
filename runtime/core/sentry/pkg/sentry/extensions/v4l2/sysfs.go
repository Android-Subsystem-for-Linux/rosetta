//go:build linux || android

package v4l2

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

// PopulateSysfs registers /sys/devices/virtual/video4linux/video0 along with
// its /sys/class/video4linux/video0 and /sys/dev/char/81:0 symlinks inside the
// real SYSFS_MAGIC hierarchy.
func PopulateSysfs(custom *sys.CustomSysfs) {
	virtual := hostdev.EnsureVirtualSysfsDir(custom, "virtual")
	virtual.Dirs["video4linux"] = &sys.CustomDir{
		Dirs: map[string]*sys.CustomDir{
			"video0": {
				Files: map[string]string{
					"dev":    fmt.Sprintf("%d:%d\n", CharMajor, VideoMinor),
					"name":   cardName + "\n",
					"index":  "0\n",
					"uevent": fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=video0\n", CharMajor, VideoMinor),
				},
				Symlinks: map[string]string{
					"subsystem": "../../../../class/video4linux",
				},
			},
		},
	}

	custom.Class["video4linux"] = &sys.CustomDir{
		Symlinks: map[string]string{
			"video0": "../../devices/virtual/video4linux/video0",
		},
	}
	custom.DevChar[fmt.Sprintf("%d:%d", CharMajor, VideoMinor)] = "../../devices/virtual/video4linux/video0"
}
