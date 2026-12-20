//go:build linux || android

package bluetooth

import (
	"bytes"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/inet"
)

// PopulateSysfs exposes /sys/devices/virtual/bluetooth/hci0 and the
// /sys/class/bluetooth/hci0 symlink inside gVisor's sysfs mount so BlueZ
// bluetoothd, libudev, and hciconfig recognize the virtual HCI controller.
func (s *Stack) PopulateSysfs(custom *sys.CustomSysfs) {
	virtual := hostdev.EnsureVirtualSysfsDir(custom, "virtual")
	btDir := hostdev.EnsureSysfsDir(&virtual.Dirs, "bluetooth")

	btDir.Dirs["hci0"] = &sys.CustomDir{
		Files: map[string]string{
			"uevent": "DEVTYPE=host\n",
			"type":   "PRIMARY\n",
			"name":   "hci0\n",
		},
		Dynamic: map[string]sys.DynamicContent{
			"address": s.sysfsAddress,
		},
		Symlinks: map[string]string{
			"subsystem": "../../../../class/bluetooth",
		},
	}

	btClass := hostdev.EnsureSysfsDir(&custom.Class, "bluetooth")
	btClass.Symlinks["hci0"] = "../../devices/virtual/bluetooth/hci0"
}

func (s *Stack) sysfsAddress(_ context.Context, buf *bytes.Buffer) error {
	addr := s.controllerBDAddr()
	buf.WriteString(formatBDAddrLower(addr))
	buf.WriteByte('\n')
	return nil
}

// BroadcastAddUevent emits a synthetic add uevent for hci0 to both kernel
// (group 1) and libudev (group 2) NETLINK_KOBJECT_UEVENT listeners.
func (s *Stack) BroadcastAddUevent(ctx context.Context, netns *inet.Namespace) {
	seq := s.ueventSeq.Add(1)
	hostdev.BroadcastUevent(ctx, netns, hostdev.UeventSpec{
		Action:    "add",
		DevPath:   "/devices/virtual/bluetooth/hci0",
		Subsystem: "bluetooth",
		DevType:   "host",
		Seqnum:    seq,
		Tags:      []string{"systemd"},
	})
}
