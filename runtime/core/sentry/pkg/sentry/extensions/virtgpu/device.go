//go:build linux || android

package virtgpu

import (
	"fmt"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/inet"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	driverName = "virtio_gpu"
	driverDate = "0"
	driverDesc = "virtio GPU"

	// mmapBase keeps DRM fake mmap offsets non-zero and disjoint from 0.
	mmapBase = uint64(0x1000_0000)
)

// Device registers /dev/dri/card0 (primary KMS node) and /dev/dri/renderD128
// (render node) in one Kernel's VFS, sharing GEM/PRIME/syncobj/KMS state.
//
// +stateify savable
type Device struct {
	socketPath string
	kmsSocket  string
	kms        *kmsState `state:"nosave"`
}

var _ vfs.Device = (*Device)(nil)

// primaryDevice wraps Device to register char 226:0 (/dev/dri/card0) with
// primary KMS semantics (automatic master on first open, flip/vblank events).
//
// +stateify savable
type primaryDevice struct {
	dev *Device
}

var _ vfs.Device = (*primaryDevice)(nil)

// NewDevice creates a virtual DRM virtio-gpu device bridging Kumquat
// (socketPath) and host KMS (kmsSocket). monoClock provides the guest kernel's
// CLOCK_MONOTONIC domain for DRM vblank and page-flip event timestamps.
func NewDevice(ctx context.Context, netns *inet.Namespace, monoClock ktime.Clock, socketPath, kmsSocket string) *Device {
	kms := newKmsState(ctx, netns, monoClock)
	d := &Device{
		socketPath: socketPath,
		kmsSocket:  kmsSocket,
		kms:        kms,
	}
	if kmsSocket != "" {
		kms.connectHost(kmsSocket)
	}
	return d
}

// Close shuts down the persistent host KMS connection if active.
func (d *Device) Close() {
	if d != nil && d.kms != nil {
		d.kms.closeHost()
	}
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

// Register installs /dev/dri/card0 (226:0) and /dev/dri/renderD128 (226:128)
// with mode 0666 in vfsObj.
func (d *Device) Register(vfsObj *vfs.VirtualFilesystem) error {
	if err := vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, CardMinor, &primaryDevice{dev: d}, &vfs.RegisterDeviceOptions{
		GroupName: "drm",
		Pathname:  "dri/card0",
		FilePerms: 0o666,
	}); err != nil {
		return fmt.Errorf("virtgpu: register dri/card0: %w", err)
	}
	if err := vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, RenderMinor, d, &vfs.RegisterDeviceOptions{
		GroupName: "drm",
		Pathname:  "dri/renderD128",
		FilePerms: 0o666,
	}); err != nil {
		return fmt.Errorf("virtgpu: register dri/renderD128: %w", err)
	}
	return nil
}

func (p *primaryDevice) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	return p.dev.openNode(ctx, mnt, dentry, opts, true)
}

// Open creates a per-open render node DRM client file description.
func (d *Device) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	return d.openNode(ctx, mnt, dentry, opts, false)
}

func (d *Device) openNode(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions, isPrimary bool) (*vfs.FileDescription, error) {
	c := &drmFD{
		dev:       d,
		isPrimary: isPrimary,
		handles:   make(map[uint32]*handleEntry),
		syncobjs:  make(map[uint32]*drmSyncobj),
		nextMmap:  mmapBase,
	}
	if err := c.file.Init(c, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		return nil, err
	}
	if isPrimary {
		d.kms.acquireMasterOnOpen(c)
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

// drmFD is one open /dev/dri/card0 or /dev/dri/renderD128 file description.
//
// +stateify savable
type drmFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev       *Device
	isPrimary bool

	mu              sync.Mutex              `state:"nosave"`
	conn            *kumquatConn            `state:"nosave"`
	ctxID           uint32                  `state:"nosave"`
	implicitCtx     bool                    `state:"nosave"`
	nextHandle      uint32                  `state:"nosave"`
	nextSyncHandle  uint32                  `state:"nosave"`
	nextMmap        uint64                  `state:"nosave"`
	handles         map[uint32]*handleEntry `state:"nosave"`
	syncobjs        map[uint32]*drmSyncobj  `state:"nosave"`
	universalPlanes bool                    `state:"nosave"`
	atomic          bool                    `state:"nosave"`
	aspectRatio     bool                    `state:"nosave"`
	cursorHotspot   bool                    `state:"nosave"`
	magic           uint32                  `state:"nosave"`
	legacyCursorFB  uint32                  `state:"nosave"`

	eventMu sync.Mutex   `state:"nosave"`
	events  [][]byte     `state:"nosave"`
	eventWQ waiter.Queue `state:"nosave"`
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
	c.nextMmap += obj.Aligned
	c.handles[h] = &handleEntry{obj: obj, mmapOffset: off, attached: attached, attachedCtx: attachedCtx, refCount: 1}
	return h
}

func (c *drmFD) Release(context.Context) {
	if c.dev != nil && c.dev.kms != nil {
		c.dev.kms.releaseClient(c)
	}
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

func (*drmFD) Epollable() bool { return true }

func (c *drmFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	if c.hasEvents() {
		return waiter.ReadableEvents & mask
	}
	return 0
}

func (c *drmFD) EventRegister(e *waiter.Entry) error {
	c.eventWQ.EventRegister(e)
	if c.hasEvents() {
		c.eventWQ.Notify(waiter.ReadableEvents)
	}
	return nil
}

func (c *drmFD) EventUnregister(e *waiter.Entry) {
	c.eventWQ.EventUnregister(e)
}

func (c *drmFD) Read(ctx context.Context, dst usermem.IOSequence, _ vfs.ReadOptions) (int64, error) {
	avail := int(dst.NumBytes())
	if avail <= 0 {
		return 0, nil
	}
	c.eventMu.Lock()
	if len(c.events) == 0 {
		c.eventMu.Unlock()
		return 0, linuxerr.ErrWouldBlock
	}
	if len(c.events[0]) > avail {
		c.eventMu.Unlock()
		return 0, linuxerr.EINVAL
	}
	var out []byte
	for len(c.events) > 0 && len(out)+len(c.events[0]) <= avail {
		out = append(out, c.events[0]...)
		c.events = c.events[1:]
	}
	c.eventMu.Unlock()
	n, err := dst.CopyOut(ctx, out)
	return int64(n), err
}

func (c *drmFD) findByMmapRangeLocked(start, end uint64) (*gemObject, uint64) {
	for _, entry := range c.handles {
		objEnd := entry.mmapOffset + entry.obj.Aligned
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
	if obj == nil || obj.Backing == nil {
		if obj != nil {
			obj.decRef()
		}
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
		return 0, ioctlVersion(ctx, io, addr, usize)
	case drmNRGetUnique:
		return 0, c.ioctlGetUnique(ctx, io, addr, usize)
	case drmNRGetMagic:
		return 0, c.ioctlGetMagic(ctx, io, addr, usize)
	case drmNRAuthMagic:
		return 0, c.ioctlAuthMagic(ctx, io, addr, usize)
	case drmNRSetMaster:
		return 0, c.dev.kms.setMaster(c)
	case drmNRDropMaster:
		return 0, c.dev.kms.dropMaster(c)
	case drmNRGetCap:
		return 0, ioctlGetCap(ctx, io, addr, usize)
	case drmNRSetClientCap:
		return 0, c.ioctlSetClientCap(ctx, io, addr, usize)
	case drmNRGemClose:
		return 0, c.ioctlGemClose(ctx, io, addr, usize)
	case drmNRPrimeHandleToFD:
		return 0, c.ioctlPrimeHandleToFD(t, io, addr, usize)
	case drmNRPrimeFDToHandle:
		return 0, c.ioctlPrimeFDToHandle(t, io, addr, usize)
	case drmNRWaitVBlank:
		return 0, c.ioctlWaitVBlank(t, io, addr, usize)
	case drmNRCrtcGetSequence:
		return 0, c.ioctlCrtcGetSequence(ctx, io, addr, usize)
	case drmNRCrtcQueueSequence:
		return 0, c.ioctlCrtcQueueSequence(ctx, io, addr, usize)
	case drmNRModeGetResources:
		return 0, c.ioctlModeGetResources(ctx, io, addr, usize)
	case drmNRModeGetCrtc:
		return 0, c.ioctlModeGetCrtc(ctx, io, addr, usize)
	case drmNRModeSetCrtc:
		return 0, c.ioctlModeSetCrtc(t, io, addr, usize)
	case drmNRModeCursor:
		return 0, c.ioctlModeCursor(t, io, addr, usize, false)
	case drmNRModeCursor2:
		return 0, c.ioctlModeCursor(t, io, addr, usize, true)
	case drmNRModeGetGamma, drmNRModeSetGamma:
		return 0, linuxerr.ENOTSUP
	case drmNRModeGetEncoder:
		return 0, c.ioctlModeGetEncoder(ctx, io, addr, usize)
	case drmNRModeGetConnector:
		return 0, c.ioctlModeGetConnector(ctx, io, addr, usize)
	case drmNRModeGetPlaneResources:
		return 0, c.ioctlModeGetPlaneResources(ctx, io, addr, usize)
	case drmNRModeGetPlane:
		return 0, c.ioctlModeGetPlane(ctx, io, addr, usize)
	case drmNRModeSetPlane:
		return 0, c.ioctlModeSetPlane(t, io, addr, usize)
	case drmNRModeGetProperty:
		return 0, c.ioctlModeGetProperty(ctx, io, addr, usize)
	case drmNRModeSetProperty:
		return 0, c.ioctlModeSetProperty(t, io, addr, usize)
	case drmNRModeGetPropBlob:
		return 0, c.ioctlModeGetPropBlob(ctx, io, addr, usize)
	case drmNRModeCreatePropBlob:
		return 0, c.ioctlModeCreatePropBlob(ctx, io, addr, usize)
	case drmNRModeDestroyPropBlob:
		return 0, c.ioctlModeDestroyPropBlob(ctx, io, addr, usize)
	case drmNRModeObjGetProperties:
		return 0, c.ioctlModeObjGetProperties(ctx, io, addr, usize)
	case drmNRModeObjSetProperty:
		return 0, c.ioctlModeObjSetProperty(t, io, addr, usize)
	case drmNRModeAddFB:
		return 0, c.ioctlModeAddFB(ctx, io, addr, usize)
	case drmNRModeAddFB2:
		return 0, c.ioctlModeAddFB2(ctx, io, addr, usize)
	case drmNRModeRmFB:
		return 0, c.ioctlModeRmFB(ctx, io, addr, usize)
	case drmNRModeCloseFB:
		return 0, c.ioctlModeCloseFB(ctx, io, addr, usize)
	case drmNRModeGetFB:
		return 0, c.ioctlModeGetFB(ctx, io, addr, usize)
	case drmNRModeGetFB2:
		return 0, c.ioctlModeGetFB2(ctx, io, addr, usize)
	case drmNRModeCreateDumb:
		return 0, c.ioctlModeCreateDumb(ctx, io, addr, usize)
	case drmNRModeMapDumb:
		return 0, c.ioctlModeMapDumb(ctx, io, addr, usize)
	case drmNRModeDestroyDumb:
		return 0, c.ioctlModeDestroyDumb(ctx, io, addr, usize)
	case drmNRModeDirtyFB:
		return 0, c.ioctlModeDirtyFB(ctx, io, addr, usize)
	case drmNRModePageFlip:
		return 0, c.ioctlModePageFlip(t, io, addr, usize)
	case drmNRModeAtomic:
		return 0, c.ioctlModeAtomic(t, io, addr, usize)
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

func ioctlVersion(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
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

func ioctlGetCap(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmGetCap]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	var val uint64
	switch u64At(buf[:], 0) {
	case drmCapDumbBuffer, drmCapVBlankHighCrtc, drmCapTimestampMonotonic,
		drmCapAddFB2Modifiers, drmCapCrtcInVBlankEvent, drmCapSyncobj, drmCapSyncobjTimeline:
		val = 1
	case drmCapDumbPreferredDepth:
		val = 24
	case drmCapDumbPreferShadow, drmCapAsyncPageFlip, drmCapPageFlipTarget, drmCapAtomicAsyncPageFlip:
		val = 0
	case drmCapPrime:
		val = drmPrimeCapImport | drmPrimeCapExport
	case drmCapCursorWidth, drmCapCursorHeight:
		val = kmsCursorDim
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

	openFlags := uint32(0) // O_RDONLY
	if flags&drmRDWR != 0 {
		openFlags = 0x2 // O_RDWR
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

	switch impl := file.Impl().(type) {
	case *dmabufFD:
		if impl.obj == nil {
			return linuxerr.EINVAL
		}
		return c.importGemObject(t, io, addr, usize, buf[:], impl.obj)
	case hostdev.ExternalDmaBuf:
		return c.importExternalDmaBuf(t, io, addr, usize, buf[:], impl)
	default:
		return linuxerr.EINVAL
	}
}

func (c *drmFD) importGemObject(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int, buf []byte, obj *gemObject) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	for handle, existing := range c.handles {
		if existing.obj == obj {
			existing.refCount++
			put32(buf, 0, handle)
			if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
				existing.refCount--
				return err
			}
			return nil
		}
	}
	attached := false
	var ctxID uint32
	var conn *kumquatConn
	if obj.kind == gemKindVirtgpu {
		var err error
		conn, err = c.ensureConnLocked()
		if err != nil {
			return err
		}
		ctxID, err = c.ensureContextLocked()
		if err != nil {
			return err
		}
		if err := conn.ctxAttachResource(ctxID, obj.resHandle); err != nil {
			return err
		}
		attached = true
	}
	obj.incRef()
	handle := c.allocHandleLocked(obj, attached, ctxID)
	put32(buf, 0, handle)
	if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
		delete(c.handles, handle)
		if attached && conn != nil {
			_ = conn.ctxDetachResource(ctxID, obj.resHandle)
		}
		obj.decRef()
		return err
	}
	return nil
}

func (c *drmFD) importExternalDmaBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int, buf []byte, ext hostdev.ExternalDmaBuf) error {
	resHandle := ext.ExternalResHandle()
	if resHandle == 0 {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	for handle, existing := range c.handles {
		if existing.obj.kind == gemKindExternal && existing.obj.resHandle == resHandle {
			existing.refCount++
			put32(buf, 0, handle)
			if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
				existing.refCount--
				return err
			}
			return nil
		}
	}
	obj, err := newExternalGemObject(ext)
	if err != nil {
		return err
	}
	handle := c.allocHandleLocked(obj, false, 0)
	put32(buf, 0, handle)
	if err := copyOutStruct(t, io, addr, buf, usize); err != nil {
		delete(c.handles, handle)
		obj.decRef()
		return err
	}
	return nil
}
