//go:build linux || android

package usb

import (
	"fmt"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const udevTagUaccess = "uaccess"

// UdevEntries builds initial /run/udev/data/c189:<minor> entries for all attached devices.
func (h *Hub) UdevEntries() map[string]string {
	h.mu.RLock()
	defer h.mu.RUnlock()
	entries := make(map[string]string, len(h.devices))
	for _, dev := range h.devices {
		key := fmt.Sprintf("c%d:%d", CharMajor, usbMinor(dev.busNum, dev.devNum))
		entries[key] = formatUdevData(dev)
	}
	return entries
}

func formatUSBInterfacesProperty(ifaces []usbIfaceRecord) string {
	if len(ifaces) == 0 {
		return ""
	}
	var b strings.Builder
	b.WriteByte(':')
	for _, iface := range ifaces {
		fmt.Fprintf(&b, "%02x%02x%02x:", iface.ifaceClass, iface.ifaceSubclass, iface.ifaceProtocol)
	}
	return b.String()
}

func formatUdevData(dev *usbDeviceRecord) string {
	var b strings.Builder
	b.WriteString("I:1000000\n")
	b.WriteString("E:ID_BUS=usb\n")
	b.WriteString("E:DEVTYPE=usb_device\n")
	fmt.Fprintf(&b, "E:ID_VENDOR_ID=%04x\n", dev.vendorID)
	fmt.Fprintf(&b, "E:ID_MODEL_ID=%04x\n", dev.productID)
	fmt.Fprintf(&b, "E:ID_REVISION=%04x\n", dev.bcdDevice)
	if dev.manufacturer != "" {
		fmt.Fprintf(&b, "E:ID_VENDOR=%s\n", hostdev.SanitizeUdevValue(dev.manufacturer))
	}
	if dev.product != "" {
		fmt.Fprintf(&b, "E:ID_MODEL=%s\n", hostdev.SanitizeUdevValue(dev.product))
	}
	if dev.serial != "" {
		fmt.Fprintf(&b, "E:ID_SERIAL_SHORT=%s\n", hostdev.SanitizeUdevValue(dev.serial))
	}
	if ifaces := formatUSBInterfacesProperty(dev.interfaces); ifaces != "" {
		fmt.Fprintf(&b, "E:ID_USB_INTERFACES=%s\n", ifaces)
	}
	b.WriteString("G:uaccess\n")
	b.WriteString("Q:uaccess\n")
	return b.String()
}

func (h *Hub) syncUdevEntry(mns *vfs.MountNamespace, dev *usbDeviceRecord, remove bool) {
	if h.kernel == nil || h.rootCreds == nil || mns == nil {
		return
	}
	key := fmt.Sprintf("c%d:%d", CharMajor, usbMinor(dev.busNum, dev.devNum))
	content := ""
	if !remove {
		content = formatUdevData(dev)
	}
	hostdev.SyncUdevEntry(
		h.kernel.SupervisorContext(),
		h.kernel,
		h.rootCreds,
		mns,
		key,
		content,
		[]string{udevTagUaccess},
		remove,
	)
}

func (h *Hub) broadcastUevent(action string, dev *usbDeviceRecord) {
	if h.kernel == nil {
		return
	}
	minor := usbMinor(dev.busNum, dev.devNum)
	devPath := fmt.Sprintf("%s/usb%d/%s", sysPlatformUsbPath, dev.busNum, dev.sysfsName())
	kernelDev := fmt.Sprintf("bus/usb/%03d/%03d", dev.busNum, dev.devNum)
	udevDev := "/dev/" + kernelDev

	extra := [][2]string{
		{"BUSNUM", fmt.Sprintf("%03d", dev.busNum)},
		{"DEVNUM", fmt.Sprintf("%03d", dev.devNum)},
		{"PRODUCT", formatProductTriple(dev.vendorID, dev.productID, dev.bcdDevice)},
		{"TYPE", fmt.Sprintf("%d/%d/%d", dev.deviceClass, dev.deviceSubclass, dev.deviceProtocol)},
		{"DRIVER", "usb"},
	}
	udevExtra := [][2]string{
		{"ID_BUS", "usb"},
		{"ID_VENDOR_ID", fmt.Sprintf("%04x", dev.vendorID)},
		{"ID_MODEL_ID", fmt.Sprintf("%04x", dev.productID)},
		{"ID_REVISION", fmt.Sprintf("%04x", dev.bcdDevice)},
	}
	if dev.manufacturer != "" {
		udevExtra = append(udevExtra, [2]string{"ID_VENDOR", hostdev.SanitizeUdevValue(dev.manufacturer)})
	}
	if dev.product != "" {
		udevExtra = append(udevExtra, [2]string{"ID_MODEL", hostdev.SanitizeUdevValue(dev.product)})
	}
	if dev.serial != "" {
		udevExtra = append(udevExtra, [2]string{"ID_SERIAL_SHORT", hostdev.SanitizeUdevValue(dev.serial)})
	}
	if ifaces := formatUSBInterfacesProperty(dev.interfaces); ifaces != "" {
		udevExtra = append(udevExtra, [2]string{"ID_USB_INTERFACES", ifaces})
	}

	hostdev.BroadcastUevent(h.kernel.SupervisorContext(), h.kernel.RootNetworkNamespace(), hostdev.UeventSpec{
		Action:        action,
		DevPath:       devPath,
		Subsystem:     "usb",
		DevType:       "usb_device",
		KernelDevName: kernelDev,
		UdevDevName:   udevDev,
		Major:         CharMajor,
		Minor:         minor,
		HasDevNumbers: true,
		Seqnum:        h.nextSeqnum.Add(1),
		Extra:         extra,
		UdevExtra:     udevExtra,
		Tags:          []string{udevTagUaccess},
	})
}
