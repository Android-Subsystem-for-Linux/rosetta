//go:build linux || android

package usb

import (
	"fmt"
	"path"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	udevMountDir   = "/run/udev"
	udevTagUaccess = "uaccess"
)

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

func sanitizeUdevValue(s string) string {
	var b strings.Builder
	for _, r := range s {
		if r == '\n' || r == '\r' || r == 0 {
			continue
		}
		if r == ' ' {
			b.WriteByte('_')
		} else {
			b.WriteRune(r)
		}
	}
	return b.String()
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
		fmt.Fprintf(&b, "E:ID_VENDOR=%s\n", sanitizeUdevValue(dev.manufacturer))
	}
	if dev.product != "" {
		fmt.Fprintf(&b, "E:ID_MODEL=%s\n", sanitizeUdevValue(dev.product))
	}
	if dev.serial != "" {
		fmt.Fprintf(&b, "E:ID_SERIAL_SHORT=%s\n", sanitizeUdevValue(dev.serial))
	}
	if ifaces := formatUSBInterfacesProperty(dev.interfaces); ifaces != "" {
		fmt.Fprintf(&b, "E:ID_USB_INTERFACES=%s\n", ifaces)
	}
	b.WriteString("G:uaccess\n")
	b.WriteString("Q:uaccess\n")
	return b.String()
}

func lookupUdevTmpfsMount(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, mns *vfs.MountNamespace) (vfs.VirtualDentry, bool) {
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	vd, err := vfsObj.GetDentryAt(ctx, creds, &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse(udevMountDir),
	}, &vfs.GetDentryOptions{})
	if err != nil {
		return vfs.VirtualDentry{}, false
	}
	fsType := vd.Mount().Filesystem().FilesystemType().Name()
	isMountRoot := vd.Dentry() == vd.Mount().Root()
	if fsType != tmpfs.Name || !isMountRoot {
		vd.DecRef(ctx)
		return vfs.VirtualDentry{}, false
	}
	return vd, true
}

func writeAtomicTmpfsFile(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, mntRoot vfs.VirtualDentry, relPath, content string) error {
	dir := path.Dir(relPath)
	if dir != "/" && dir != "." {
		if err := vfsObj.MkdirAllAt(ctx, dir, mntRoot, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
			return err
		}
	}
	tmpPath := path.Join(dir, "."+path.Base(relPath)+".tmp")
	tmpPop := &vfs.PathOperation{Root: mntRoot, Start: mntRoot, Path: fspath.Parse(tmpPath)}
	_ = vfsObj.UnlinkAt(ctx, creds, tmpPop)
	fd, err := vfsObj.OpenAt(ctx, creds, tmpPop, &vfs.OpenOptions{
		Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_EXCL | linux.O_NOFOLLOW,
		Mode:  0o644,
	})
	if err != nil {
		return err
	}
	_, writeErr := fd.Write(ctx, usermem.BytesIOSequence([]byte(content)), vfs.WriteOptions{})
	fd.DecRef(ctx)
	if writeErr != nil {
		_ = vfsObj.UnlinkAt(ctx, creds, tmpPop)
		return writeErr
	}
	dstPop := &vfs.PathOperation{Root: mntRoot, Start: mntRoot, Path: fspath.Parse(relPath)}
	if err := vfsObj.RenameAt(ctx, creds, tmpPop, dstPop, &vfs.RenameOptions{}); err != nil {
		_ = vfsObj.UnlinkAt(ctx, creds, tmpPop)
		return err
	}
	return nil
}

func (h *Hub) syncUdevEntry(mns *vfs.MountNamespace, dev *usbDeviceRecord, remove bool) {
	if h.kernel == nil || h.rootCreds == nil || mns == nil {
		return
	}
	ctx := vfs.WithMountNamespace(h.kernel.SupervisorContext(), mns)
	vfsObj := h.kernel.VFS()
	udevVD, ok := lookupUdevTmpfsMount(ctx, vfsObj, h.rootCreds, mns)
	if !ok {
		return
	}
	defer udevVD.DecRef(ctx)

	tmpMnt := vfsObj.NewDisconnectedMount(
		udevVD.Mount().Filesystem(),
		udevVD.Dentry(),
		&vfs.MountOptions{ReadOnly: false},
	)
	defer tmpMnt.DecRef(ctx)
	mntRoot := vfs.MakeVirtualDentry(tmpMnt, tmpMnt.Root())

	key := fmt.Sprintf("c%d:%d", CharMajor, usbMinor(dev.busNum, dev.devNum))
	dataRel := path.Join("/data", key)
	tagRel := path.Join("/tags", udevTagUaccess, key)

	if remove {
		for _, p := range []string{dataRel, tagRel} {
			err := vfsObj.UnlinkAt(ctx, h.rootCreds, &vfs.PathOperation{
				Root:  mntRoot,
				Start: mntRoot,
				Path:  fspath.Parse(p),
			})
			if err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
				continue
			}
		}
		return
	}

	_ = writeAtomicTmpfsFile(ctx, vfsObj, h.rootCreds, mntRoot, dataRel, formatUdevData(dev))
	_ = writeAtomicTmpfsFile(ctx, vfsObj, h.rootCreds, mntRoot, tagRel, "")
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
		udevExtra = append(udevExtra, [2]string{"ID_VENDOR", sanitizeUdevValue(dev.manufacturer)})
	}
	if dev.product != "" {
		udevExtra = append(udevExtra, [2]string{"ID_MODEL", sanitizeUdevValue(dev.product)})
	}
	if dev.serial != "" {
		udevExtra = append(udevExtra, [2]string{"ID_SERIAL_SHORT", sanitizeUdevValue(dev.serial)})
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
