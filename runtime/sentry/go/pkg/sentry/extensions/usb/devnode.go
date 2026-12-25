//go:build linux || android

package usb

import (
	"fmt"
	"path"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/dev"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

type usbCharDevice struct {
	hub       *Hub
	deviceID  uint32
	busNum    uint8
	isRootHub bool
}

var _ vfs.Device = (*usbCharDevice)(nil)

func (d *usbCharDevice) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	if d.isRootHub {
		return d.hub.openRootHub(ctx, d.busNum, mnt, dentry, opts)
	}
	return d.hub.openDevice(ctx, d.deviceID, mnt, dentry, opts)
}

func devRelativePath(busNum, devNum uint8) string {
	return fmt.Sprintf("bus/usb/%03d/%03d", busNum, devNum)
}

func (h *Hub) registerVFSNode(busNum, devNum uint8, perms uint16, devImpl *usbCharDevice) error {
	if h.kernel == nil {
		return nil
	}
	minor := usbMinor(busNum, devNum)
	return h.kernel.VFS().RegisterDevice(vfs.CharDevice, CharMajor, minor, devImpl, &vfs.RegisterDeviceOptions{
		GroupName: "usb_device",
		Pathname:  devRelativePath(busNum, devNum),
		FilePerms: perms,
	})
}

func (h *Hub) unregisterVFSNode(busNum, devNum uint8, devImpl *usbCharDevice) {
	if h.kernel == nil || devImpl == nil {
		return
	}
	minor := usbMinor(busNum, devNum)
	h.kernel.VFS().UnregisterDevice(vfs.CharDevice, CharMajor, minor, devImpl)
}

func (h *Hub) devPrefixInMNS(ctx context.Context, vfsObj *vfs.VirtualFilesystem, root vfs.VirtualDentry) (string, bool) {
	if root.Mount().Filesystem().FilesystemType().Name() == dev.Name {
		return "/", true
	}
	devVD, err := vfsObj.GetDentryAt(ctx, h.rootCreds, &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse("/dev"),
	}, &vfs.GetDentryOptions{})
	if err != nil {
		return "", false
	}
	devVD.DecRef(ctx)
	return "/dev/", true
}

func (h *Hub) createDevNodeInMNS(mns *vfs.MountNamespace, busNum, devNum uint8, perms uint16) {
	if h.kernel == nil || h.rootCreds == nil || mns == nil {
		return
	}
	ctx := vfs.WithMountNamespace(h.kernel.SupervisorContext(), mns)
	vfsObj := h.kernel.VFS()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)

	prefix, ok := h.devPrefixInMNS(ctx, vfsObj, root)
	if !ok {
		return
	}
	minor := usbMinor(busNum, devNum)
	devPath := prefix + devRelativePath(busNum, devNum)
	mode := linux.S_IFCHR | linux.FileMode(perms)
	_ = dev.CreateDeviceFile(ctx, vfsObj, h.rootCreds, root, devPath, CharMajor, minor, mode, nil, nil)
}

func (h *Hub) removeDevNodeInMNS(mns *vfs.MountNamespace, busNum, devNum uint8, removeBusDir bool) {
	if h.kernel == nil || h.rootCreds == nil || mns == nil {
		return
	}
	ctx := vfs.WithMountNamespace(h.kernel.SupervisorContext(), mns)
	vfsObj := h.kernel.VFS()
	root := mns.Root(ctx)
	defer root.DecRef(ctx)

	prefix, ok := h.devPrefixInMNS(ctx, vfsObj, root)
	if !ok {
		return
	}
	minor := usbMinor(busNum, devNum)
	devPath := prefix + devRelativePath(busNum, devNum)
	charLink := fmt.Sprintf("%schar/%d:%d", prefix, CharMajor, minor)

	for _, p := range []string{devPath, charLink} {
		err := vfsObj.UnlinkAt(ctx, h.rootCreds, &vfs.PathOperation{
			Root:  root,
			Start: root,
			Path:  fspath.Parse(p),
		})
		if err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
			continue
		}
	}

	if removeBusDir {
		busDir := path.Dir(devPath)
		_ = vfsObj.RmdirAt(ctx, h.rootCreds, &vfs.PathOperation{
			Root:  root,
			Start: root,
			Path:  fspath.Parse(busDir),
		})
	}
}
