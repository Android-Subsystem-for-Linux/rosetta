//go:build linux || android

package virtgpu

import (
	"fmt"
	"sync"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	driverName = "virtio_gpu"
	driverDate = "0"
	driverDesc = "virtio GPU"

	// mmapBase keeps DRM fake mmap offsets non-zero and disjoint from 0.
	mmapBase = uint64(0x1000_0000)
)

// Device registers /dev/dri/renderD128 in one Kernel's VFS and serves each open
// by lazily connecting to socketPath (the host Kumquat SOCK_SEQPACKET UDS).
//
// +stateify savable
type Device struct {
	socketPath string
}

var _ vfs.Device = (*Device)(nil)

// NewDevice creates a virtual DRM virtio-gpu render node bridging socketPath.
func NewDevice(socketPath string) *Device {
	return &Device{socketPath: socketPath}
}

// HostCaps summarizes hardware graphics and media capabilities reported by the
// host DisplayRole Kumquat server.
type HostCaps struct {
	HasVulkan      bool
	HasZink        bool
	HasVideoDecode bool
}

// QueryHostCaps queries the host Kumquat server once and reports hardware
// Vulkan, Mesa Zink, and hardware video decode capability bits.
func QueryHostCaps(socketPath string) HostCaps {
	if socketPath == "" {
		return HostCaps{}
	}
	conn, err := dialKumquat(socketPath)
	if err != nil {
		return HostCaps{}
	}
	defer func() { _ = conn.close() }()
	hasVulkan := conn.capsetMask&(1<<virtgpuCapsetGfxstreamVulkan) != 0
	flags, err := conn.queryHostCaps()
	if err != nil {
		return HostCaps{HasVulkan: hasVulkan}
	}
	return HostCaps{
		HasVulkan:      hasVulkan || flags&kumquatHostCapVulkan != 0,
		HasZink:        flags&kumquatHostCapZink != 0,
		HasVideoDecode: flags&kumquatHostCapVideoDecode != 0,
	}
}

// Register installs /dev/dri/renderD128 (char 226:128, 0666) in vfsObj.
func (d *Device) Register(vfsObj *vfs.VirtualFilesystem) error {
	return vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, RenderMinor, d, &vfs.RegisterDeviceOptions{
		GroupName: "drm",
		Pathname:  "dri/renderD128",
		FilePerms: 0o666,
	})
}

// MountSysfs mounts a read-only tmpfs over /sys/dev/char with the minimal
// platform DRM metadata required by libdrm's drmGetDevices2 discovery, running
// optional extra populators before sealing /sys/dev/char read-only.
func MountSysfs(
	ctx context.Context,
	vfsObj *vfs.VirtualFilesystem,
	creds *auth.Credentials,
	root vfs.VirtualDentry,
	populateExtra func(context.Context, *vfs.VirtualFilesystem, *auth.Credentials, vfs.VirtualDentry) error,
) error {
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/sys/dev/char")}
	mnt, err := vfsObj.MountAt(ctx, creds, "tmpfs", target, tmpfs.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	})
	if err != nil {
		return fmt.Errorf("virtgpu: mount /sys/dev/char: %w", err)
	}
	devDir := fmt.Sprintf("/sys/dev/char/%d:%d", CharMajor, RenderMinor)
	if err := vfsObj.MkdirAllAt(ctx, devDir+"/device/drm/renderD128", root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return fmt.Errorf("virtgpu: mkdir sysfs drm node: %w", err)
	}
	if err := writeSysfsFile(ctx, vfsObj, creds, root, devDir+"/uevent",
		fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=dri/renderD128\n", CharMajor, RenderMinor)); err != nil {
		return err
	}
	if err := writeSysfsFile(ctx, vfsObj, creds, root, devDir+"/device/uevent",
		"MODALIAS=platform:virtio_gpu\n"); err != nil {
		return err
	}
	subsysPop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(devDir + "/device/subsystem")}
	if err := vfsObj.SymlinkAt(ctx, creds, subsysPop, "../../../../bus/platform"); err != nil {
		return fmt.Errorf("virtgpu: symlink sysfs subsystem: %w", err)
	}
	if populateExtra != nil {
		if err := populateExtra(ctx, vfsObj, creds, root); err != nil {
			return err
		}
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
		return fmt.Errorf("virtgpu: create %s: %w", filePath, err)
	}
	defer fd.DecRef(ctx)
	n, err := fd.Write(ctx, usermem.BytesIOSequence([]byte(content)), vfs.WriteOptions{})
	if err != nil {
		return fmt.Errorf("virtgpu: write %s: %w", filePath, err)
	}
	if n != int64(len(content)) {
		return fmt.Errorf("virtgpu: short write %s (%d/%d)", filePath, n, len(content))
	}
	return nil
}

// Open creates a per-open DRM client file description.
func (d *Device) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	c := &drmFD{
		dev:      d,
		handles:  make(map[uint32]*handleEntry),
		syncobjs: make(map[uint32]*drmSyncobj),
		nextMmap: mmapBase,
	}
	if err := c.file.Init(c, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		return nil, err
	}
	return &c.file, nil
}

type handleEntry struct {
	obj         *gemObject
	mmapOffset  uint64
	attached    bool
	attachedCtx uint32
	refCount    uint32
}

// drmFD is one open /dev/dri/renderD128 file description.
//
// +stateify savable
type drmFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev *Device

	mu             sync.Mutex              `state:"nosave"`
	conn           *kumquatConn            `state:"nosave"`
	ctxID          uint32                  `state:"nosave"`
	implicitCtx    bool                    `state:"nosave"`
	nextHandle     uint32                  `state:"nosave"`
	nextSyncHandle uint32                  `state:"nosave"`
	nextMmap       uint64                  `state:"nosave"`
	handles        map[uint32]*handleEntry `state:"nosave"`
	syncobjs       map[uint32]*drmSyncobj  `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*drmFD)(nil)

func (c *drmFD) ensureConnLocked() (*kumquatConn, error) {
	if c.conn != nil {
		return c.conn, nil
	}
	conn, err := dialKumquat(c.dev.socketPath)
	if err != nil {
		return nil, err
	}
	c.conn = conn
	return conn, nil
}

// ensureContextLocked lazily assigns a unique non-zero Kumquat context to open
// DRM FDs that allocate or import GEM buffers without calling CONTEXT_INIT
// (e.g. kCapsetNone / GBM / dmabuf importers), so cross-process ColorBuffer
// attachment counts and crash cleanup stay isolated per client.
func (c *drmFD) ensureContextLocked() (uint32, error) {
	if c.ctxID != 0 {
		return c.ctxID, nil
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		return 0, err
	}
	ctxID, err := conn.ctxCreate(0, "drm-gem")
	if err != nil {
		return 0, err
	}
	c.ctxID = ctxID
	c.implicitCtx = true
	return ctxID, nil
}

func (c *drmFD) allocHandleLocked(obj *gemObject, attached bool, attachedCtx uint32) uint32 {
	c.nextHandle++
	if c.nextHandle == 0 {
		c.nextHandle = 1
	}
	for {
		if _, used := c.handles[c.nextHandle]; !used {
			break
		}
		c.nextHandle++
		if c.nextHandle == 0 {
			c.nextHandle = 1
		}
	}
	h := c.nextHandle
	off := c.nextMmap
	c.nextMmap += obj.aligned
	c.handles[h] = &handleEntry{obj: obj, mmapOffset: off, attached: attached, attachedCtx: attachedCtx, refCount: 1}
	return h
}

func (c *drmFD) Release(context.Context) {
	c.mu.Lock()
	conn := c.conn
	ctxID := c.ctxID
	handles := c.handles
	syncobjs := c.syncobjs
	c.conn = nil
	c.ctxID = 0
	c.implicitCtx = false
	c.handles = nil
	c.syncobjs = nil
	c.mu.Unlock()

	for _, sobj := range syncobjs {
		sobj.decRef(conn)
	}
	for _, entry := range handles {
		if conn != nil && entry.attached {
			_ = conn.ctxDetachResource(entry.attachedCtx, entry.obj.resHandle)
		}
		entry.obj.decRef()
	}
	if conn != nil {
		if ctxID != 0 {
			_ = conn.ctxDestroy(ctxID)
		}
		_ = conn.close()
	}
}

func (c *drmFD) findByMmapRangeLocked(start, end uint64) (*gemObject, uint64) {
	for _, entry := range c.handles {
		objEnd := entry.mmapOffset + entry.obj.aligned
		if start >= entry.mmapOffset && end <= objEnd {
			return entry.obj, entry.mmapOffset
		}
	}
	return nil, 0
}

func (c *drmFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	if opts.Length == 0 || opts.Length > ^uint64(0)-opts.Offset {
		return linuxerr.EINVAL
	}
	end := opts.Offset + opts.Length
	c.mu.Lock()
	obj, base := c.findByMmapRangeLocked(opts.Offset, end)
	if obj != nil {
		obj.incRef()
	}
	c.mu.Unlock()
	if obj == nil {
		return linuxerr.EINVAL
	}
	opts.Offset -= base
	opts.MaxPerms = opts.MaxPerms.Intersect(hostarch.ReadWrite)
	opts.Mappable = obj
	opts.MappingIdentity = obj
	return nil
}

func (c *drmFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	cmd := args[1].Uint()
	if iocType(cmd) != drmIoctlBase {
		return 0, linuxerr.ENOTTY
	}
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	addr := args[2].Pointer()
	usize := iocSize(cmd)
	switch iocNR(cmd) {
	case drmNRVersion:
		return 0, c.ioctlVersion(ctx, io, addr, usize)
	case drmNRGetCap:
		return 0, c.ioctlGetCap(ctx, io, addr, usize)
	case drmNRGemClose:
		return 0, c.ioctlGemClose(ctx, io, addr, usize)
	case drmNRPrimeHandleToFD:
		return 0, c.ioctlPrimeHandleToFD(t, io, addr, usize)
	case drmNRPrimeFDToHandle:
		return 0, c.ioctlPrimeFDToHandle(t, io, addr, usize)
	case drmNRSyncobjCreate:
		return 0, c.ioctlSyncobjCreate(ctx, io, addr, usize)
	case drmNRSyncobjDestroy:
		return 0, c.ioctlSyncobjDestroy(ctx, io, addr, usize)
	case drmNRSyncobjHandleToFD:
		return 0, c.ioctlSyncobjHandleToFD(t, io, addr, usize)
	case drmNRSyncobjFDToHandle:
		return 0, c.ioctlSyncobjFDToHandle(t, io, addr, usize)
	case drmNRSyncobjWait:
		return 0, c.ioctlSyncobjWait(t, io, addr, usize)
	case drmNRSyncobjReset:
		return 0, c.ioctlSyncobjReset(ctx, io, addr, usize)
	case drmNRSyncobjSignal:
		return 0, c.ioctlSyncobjSignal(ctx, io, addr, usize)
	case drmNRSyncobjTimelineWait:
		return 0, c.ioctlSyncobjTimelineWait(t, io, addr, usize)
	case drmNRSyncobjQuery:
		return 0, c.ioctlSyncobjQuery(ctx, io, addr, usize)
	case drmNRSyncobjTransfer:
		return 0, c.ioctlSyncobjTransfer(ctx, io, addr, usize)
	case drmNRSyncobjTimelineSignal:
		return 0, c.ioctlSyncobjTimelineSignal(ctx, io, addr, usize)
	case drmNRSyncobjEventfd:
		return 0, c.ioctlSyncobjEventfd(t, io, addr, usize)
	case drmNRVirtgpuGetParam:
		return 0, c.ioctlGetParam(ctx, io, addr, usize)
	case drmNRVirtgpuGetCaps:
		return 0, c.ioctlGetCaps(ctx, io, addr, usize)
	case drmNRVirtgpuContextInit:
		return 0, c.ioctlContextInit(ctx, io, addr, usize)
	case drmNRVirtgpuResourceCreate:
		return 0, c.ioctlResourceCreate(ctx, io, addr, usize)
	case drmNRVirtgpuResourceCreateBlob:
		return 0, c.ioctlResourceCreateBlob(ctx, io, addr, usize)
	case drmNRVirtgpuResourceInfo:
		return 0, c.ioctlResourceInfo(ctx, io, addr, usize)
	case drmNRVirtgpuMap:
		return 0, c.ioctlMap(ctx, io, addr, usize)
	case drmNRVirtgpuTransferToHost:
		return 0, c.ioctlTransfer(ctx, io, addr, usize, kumquatCmdTransferToHost)
	case drmNRVirtgpuTransferFromHost:
		return 0, c.ioctlTransfer(ctx, io, addr, usize, kumquatCmdTransferFromHost)
	case drmNRVirtgpuWait:
		return 0, c.ioctlWait(t, io, addr, usize)
	case drmNRVirtgpuExecbuffer:
		return 0, c.ioctlExecbuffer(t, io, addr, usize)
	default:
		return 0, linuxerr.EINVAL
	}
}

func (c *drmFD) ioctlVersion(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmVersion]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	// DrmVirtGpuDevice::openDevice requires name=="virtio_gpu" and version_major==0.
	put32(buf[:], 0, 0)
	put32(buf[:], 4, 1)
	put32(buf[:], 8, 0)
	if err := copyDRMString(ctx, io, buf[:], 16, 24, driverName); err != nil {
		return err
	}
	if err := copyDRMString(ctx, io, buf[:], 32, 40, driverDate); err != nil {
		return err
	}
	if err := copyDRMString(ctx, io, buf[:], 48, 56, driverDesc); err != nil {
		return err
	}
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func copyDRMString(ctx context.Context, io usermem.IO, buf []byte, lenOff, ptrOff int, val string) error {
	userLen := u64At(buf, lenOff)
	userPtr := u64At(buf, ptrOff)
	if userPtr != 0 && userLen > 0 {
		n := min(int(userLen), len(val))
		if _, err := io.CopyOut(ctx, hostarch.Addr(userPtr), []byte(val[:n]), usermem.IOOpts{}); err != nil {
			return err
		}
	}
	put64(buf, lenOff, uint64(len(val)))
	return nil
}

func (c *drmFD) ioctlGetCap(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmGetCap]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	var val uint64
	switch u64At(buf[:], 0) {
	case drmCapPrime:
		val = drmPrimeCapImport | drmPrimeCapExport
	case drmCapTimestampMonotonic, drmCapSyncobj, drmCapSyncobjTimeline:
		val = 1
	case drmCapDumbBuffer:
		val = 0
	default:
		return linuxerr.EINVAL
	}
	put64(buf[:], 8, val)
	return copyOutStruct(ctx, io, addr, buf[:], usize)
}

func (c *drmFD) ioctlGemClose(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmGemClose]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := u32At(buf[:], 0)
	c.mu.Lock()
	entry, ok := c.handles[boHandle]
	var releaseObj *gemObject
	if ok {
		entry.refCount--
		if entry.refCount == 0 {
			delete(c.handles, boHandle)
			if c.conn != nil && entry.attached {
				_ = c.conn.ctxDetachResource(entry.attachedCtx, entry.obj.resHandle)
			}
			releaseObj = entry.obj
		}
	}
	c.mu.Unlock()
	if !ok {
		return linuxerr.EINVAL
	}
	if releaseObj != nil {
		releaseObj.decRef()
	}
	return nil
}

func (c *drmFD) ioctlPrimeHandleToFD(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmPrimeHandle]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	boHandle := u32At(buf[:], 0)
	flags := u32At(buf[:], 4)
	if flags&^uint32(drmCloexec|drmRDWR) != 0 {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	entry, ok := c.handles[boHandle]
	if ok {
		entry.obj.incRef()
	}
	c.mu.Unlock()
	if !ok {
		return linuxerr.ENOENT
	}
	defer entry.obj.decRef()

	openFlags := uint32(linux.O_RDONLY)
	if flags&drmRDWR != 0 {
		openFlags = linux.O_RDWR
	}
	desc, err := newDmabufFD(t, entry.obj, openFlags)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	num, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: flags&drmCloexec != 0})
	if err != nil {
		return err
	}
	put32(buf[:], 8, uint32(num))
	if err := copyOutStruct(t, io, addr, buf[:], usize); err != nil {
		if removed := t.FDTable().Remove(t, num); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}

func (c *drmFD) ioctlPrimeFDToHandle(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmPrimeHandle]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	fdNum := int32(u32At(buf[:], 8))
	file := t.GetFile(fdNum)
	if file == nil {
		return linuxerr.EBADF
	}
	defer file.DecRef(t)
	dmabuf, ok := file.Impl().(*dmabufFD)
	if !ok || dmabuf.obj == nil {
		return linuxerr.EINVAL
	}
	obj := dmabuf.obj
	c.mu.Lock()
	defer c.mu.Unlock()
	for handle, existing := range c.handles {
		if existing.obj == obj {
			existing.refCount++
			put32(buf[:], 0, handle)
			if err := copyOutStruct(t, io, addr, buf[:], usize); err != nil {
				existing.refCount--
				return err
			}
			return nil
		}
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	ctxID, err := c.ensureContextLocked()
	if err != nil {
		return err
	}
	if err := conn.ctxAttachResource(ctxID, obj.resHandle); err != nil {
		return err
	}
	obj.incRef()
	handle := c.allocHandleLocked(obj, true, ctxID)
	put32(buf[:], 0, handle)
	if err := copyOutStruct(t, io, addr, buf[:], usize); err != nil {
		delete(c.handles, handle)
		_ = conn.ctxDetachResource(ctxID, obj.resHandle)
		obj.decRef()
		return err
	}
	return nil
}
