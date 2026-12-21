//go:build linux || android

package v4l2

import (
	"fmt"
	"math"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	cameraDriverName = "asl_camera"
	camMinCaptureBuf = 2
)

type camFmtDesc struct {
	fourcc uint32
	desc   string
}

var camCaptureFormats = []camFmtDesc{
	{fourcc: pixFmtNV12, desc: "Y/UV 4:2:0"},
	{fourcc: pixFmtYU12, desc: "Planar YUV 4:2:0"},
	{fourcc: pixFmtYUYV, desc: "YUYV 4:2:2"},
}

// CameraDevice registers one Android camera as /dev/video<minor> (char 81:<minor>)
// in VFS. Metadata ioctls are served purely from cached CameraInfo; CameraTrade
// is only dialed and opened when userspace calls VIDIOC_STREAMON.
//
// +stateify savable
type CameraDevice struct {
	socketPath string
	minor      uint32
	info       CameraInfo         `state:"nosave"`
	ensureHost EnsureHostFunc     `state:"nosave"`
	broker     *hostdev.AhbBroker `state:"nosave"`
}

var _ vfs.Device = (*CameraDevice)(nil)

// NewCameraDevice creates a virtual V4L2 capture device for one Android camera.
func NewCameraDevice(
	socketPath string,
	minor uint32,
	info CameraInfo,
	ensureHost EnsureHostFunc,
	broker *hostdev.AhbBroker,
) *CameraDevice {
	if info.Name == "" {
		info.Name = fmt.Sprintf("ASL Camera %d", info.CameraIndex)
	}
	return &CameraDevice{
		socketPath: socketPath,
		minor:      minor,
		info:       info,
		ensureHost: ensureHost,
		broker:     broker,
	}
}

// SysfsNode describes /dev/video<minor> for sysfs and udev database generation.
func (d *CameraDevice) SysfsNode() SysfsNode {
	return SysfsNode{
		Minor:         d.minor,
		Name:          fmt.Sprintf("video%d", d.minor),
		Product:       d.info.Name,
		IsCaptureOnly: true,
	}
}

// Register installs /dev/video<minor> (char 81:<minor>, 0666) in vfsObj.
func (d *CameraDevice) Register(vfsObj *vfs.VirtualFilesystem) error {
	return vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, d.minor, d, &vfs.RegisterDeviceOptions{
		GroupName: "video",
		Pathname:  fmt.Sprintf("video%d", d.minor),
		FilePerms: 0o666,
	})
}

// Open returns a camera V4L2 file description initialized from cached metadata
// without opening host camera hardware.
func (d *CameraDevice) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	w, h, fps := d.defaultGeometry()
	c := &cameraFD{
		dev:       d,
		fourcc:    pixFmtNV12,
		width:     w,
		height:    h,
		bpl:       defaultBytesPerLine(pixFmtNV12, w),
		sizeImage: calcFrameSize(pixFmtNV12, w, h),
		fps:       fps,
		color:     colorMetaToV4L2(0, 0, 0, w, h),
	}
	if err := c.file.Init(c, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		return nil, err
	}
	return &c.file, nil
}

func (d *CameraDevice) defaultGeometry() (w, h, fps uint32) {
	if len(d.info.Sizes) > 0 {
		s := d.info.Sizes[0]
		fps = s.MaxFPS
		if fps == 0 {
			fps = 30
		}
		return s.Width, s.Height, fps
	}
	w, h = clampAlignDims(1280, 720, d.info.MinWidth, d.info.MaxWidth, 2, d.info.MinHeight, d.info.MaxHeight, 2)
	return w, h, 30
}

func (d *CameraDevice) snapResolution(reqW, reqH uint32) (w, h, maxFPS uint32) {
	if len(d.info.Sizes) == 0 {
		w, h = clampAlignDims(reqW, reqH, d.info.MinWidth, d.info.MaxWidth, 2, d.info.MinHeight, d.info.MaxHeight, 2)
		return w, h, 30
	}
	if reqW == 0 || reqH == 0 {
		s := d.info.Sizes[0]
		return s.Width, s.Height, max(s.MaxFPS, 1)
	}
	best := d.info.Sizes[0]
	bestDist := uint64(math.MaxUint64)
	for _, s := range d.info.Sizes {
		dw := int64(s.Width) - int64(reqW)
		dh := int64(s.Height) - int64(reqH)
		dist := uint64(dw*dw + dh*dh)
		if dist < bestDist {
			bestDist = dist
			best = s
		}
	}
	return best.Width, best.Height, max(best.MaxFPS, 1)
}

func (d *CameraDevice) maxFPSForSize(w, h uint32) uint32 {
	for _, s := range d.info.Sizes {
		if s.Width == w && s.Height == h && s.MaxFPS > 0 {
			return s.MaxFPS
		}
	}
	return 30
}

type cameraSlot struct {
	index       uint32
	mmapOffset  uint64
	length      uint64
	obj         *mmapObject
	ref         *cameraSlotRef
	mapped      bool
	queued      bool
	sentHost    bool
	done        bool
	bytesUsed   uint32
	sequence    uint32
	timestampNs int64
	width       uint32
	height      uint32
	poolID      uint64
	bufID       uint64
	generation  uint64
	fenceFD     int
}

func (s *cameraSlot) closePendingFence() {
	if s.fenceFD >= 0 {
		_ = unix.Close(s.fenceFD)
		s.fenceFD = -1
	}
}

// cameraFD is one open /dev/video0..N V4L2 capture instance.
//
// +stateify savable
type cameraFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev *CameraDevice

	mu     sync.Mutex    `state:"nosave"`
	wq     waiter.Queue  `state:"nosave"`
	client *cameraClient `state:"nosave"`

	streaming      bool          `state:"nosave"`
	starting       bool          `state:"nosave"`
	startDone      chan struct{} `state:"nosave"`
	closed         bool          `state:"nosave"`
	streamMode     uint32        `state:"nosave"`
	hasExportedBuf bool          `state:"nosave"`
	hasCPUMmap     bool          `state:"nosave"`
	fatalErr       error         `state:"nosave"`

	fourcc    uint32    `state:"nosave"`
	width     uint32    `state:"nosave"`
	height    uint32    `state:"nosave"`
	bpl       uint32    `state:"nosave"`
	sizeImage uint32    `state:"nosave"`
	fps       uint32    `state:"nosave"`
	color     v4l2Color `state:"nosave"`

	slots     []*cameraSlot `state:"nosave"`
	doneSlots []uint32      `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*cameraFD)(nil)

func (c *cameraFD) Release(ctx context.Context) {
	c.mu.Lock()
	c.closed = true
	for c.starting {
		done := c.startDone
		c.mu.Unlock()
		<-done
		c.mu.Lock()
	}
	c.mu.Unlock()

	client := c.stopStreamInternal(false)
	if client != nil {
		_ = client.stopStream()
		client.close()
	}
	c.mu.Lock()
	slots := c.slots
	c.slots = nil
	c.doneSlots = nil
	c.mu.Unlock()
	for _, s := range slots {
		s.closePendingFence()
		if s.ref != nil {
			s.ref.detachClient()
			s.ref.decRef(ctx)
		}
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
}

func (c *cameraFD) stopStreamInternal(notify bool) *cameraClient {
	c.mu.Lock()
	for c.starting {
		done := c.startDone
		c.mu.Unlock()
		<-done
		c.mu.Lock()
	}
	client := c.client
	c.client = nil
	c.streaming = false
	for _, s := range c.slots {
		s.closePendingFence()
		s.queued = false
		s.sentHost = false
		s.done = false
		if s.ref != nil {
			s.ref.detachClient()
		}
	}
	c.doneSlots = nil
	c.mu.Unlock()
	if notify {
		c.wq.Notify(waiter.ReadableEvents)
	}
	return client
}

func (*cameraFD) Epollable() bool { return true }

func (c *cameraFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	c.mu.Lock()
	defer c.mu.Unlock()
	var ready waiter.EventMask
	if c.streaming && (len(c.doneSlots) > 0 || c.fatalErr != nil) {
		ready |= waiter.ReadableEvents
	}
	if c.fatalErr != nil {
		ready |= waiter.EventErr
	}
	return ready & mask
}

func (c *cameraFD) EventRegister(e *waiter.Entry) error {
	c.wq.EventRegister(e)
	if ready := c.Readiness(e.Mask()); ready != 0 {
		c.wq.Notify(ready)
	}
	return nil
}

func (c *cameraFD) EventUnregister(e *waiter.Entry) { c.wq.EventUnregister(e) }

func (c *cameraFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.streaming && c.streamMode == camStreamModeHWAhb {
		return linuxerr.EINVAL
	}
	for _, s := range c.slots {
		if opts.Offset != s.mmapOffset {
			continue
		}
		if s.obj == nil {
			obj, err := allocMemfdMmapObject("asl-camera-slot", uint64(0x3000+s.index), s.length)
			if err != nil {
				return err
			}
			s.obj = obj
			if s.ref != nil {
				s.ref.bindMode(context.Background(), c.client, false, s.obj, c.width, c.height, c.fourcc, s.length)
			}
		}
		if err := configureSlotMMap(opts, s.obj, 0); err != nil {
			return err
		}
		s.mapped = true
		c.hasCPUMmap = true
		return nil
	}
	return linuxerr.EINVAL
}

func (c *cameraFD) onFrameReady(ev camFrameReadyEvent) {
	c.mu.Lock()
	if !c.streaming || int(ev.slotIndex) >= len(c.slots) {
		c.mu.Unlock()
		if ev.fenceFD >= 0 {
			_ = unix.Close(ev.fenceFD)
		}
		return
	}
	s := c.slots[ev.slotIndex]
	if !s.queued {
		c.mu.Unlock()
		if ev.fenceFD >= 0 {
			_ = unix.Close(ev.fenceFD)
		}
		return
	}
	s.closePendingFence()
	s.fenceFD = ev.fenceFD
	s.bytesUsed = ev.bytesUsed
	if s.bytesUsed == 0 {
		s.bytesUsed = c.sizeImage
	}
	if s.length > 0 && uint64(s.bytesUsed) > s.length {
		s.bytesUsed = uint32(s.length)
	}
	s.width = ev.width
	s.height = ev.height
	s.sequence = ev.sequence
	s.timestampNs = ev.timestampNs
	s.poolID = ev.poolID
	s.bufID = ev.bufID
	s.generation = ev.generation
	s.queued = false
	s.sentHost = false
	s.done = true
	c.doneSlots = append(c.doneSlots, ev.slotIndex)
	c.mu.Unlock()
	c.wq.Notify(waiter.ReadableEvents)
}

func (c *cameraFD) onCameraError(err error) {
	c.mu.Lock()
	if c.fatalErr == nil {
		c.fatalErr = err
	}
	c.mu.Unlock()
	c.wq.Notify(waiter.ReadableEvents | waiter.EventErr)
}

func (c *cameraFD) nonBlocking() bool {
	return c.file.StatusFlags()&linux.O_NONBLOCK != 0
}
