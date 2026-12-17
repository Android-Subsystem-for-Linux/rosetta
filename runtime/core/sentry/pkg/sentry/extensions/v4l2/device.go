//go:build linux || android

package v4l2

import (
	"math"
	"sync"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	driverName = "asl_video"
	cardName   = "ASL Hardware Video Decoder"
	busInfo    = "platform:asl-video"
)

// Device registers /dev/video0 (char 81:0) in one Kernel's VFS and opens a
// dedicated host video decoder connection per open file description.
//
// +stateify savable
type Device struct {
	socketPath string
}

var _ vfs.Device = (*Device)(nil)

// NewDevice creates a virtual V4L2 M2M video decoder device bridging socketPath.
func NewDevice(socketPath string) *Device {
	return &Device{socketPath: socketPath}
}

// Register installs /dev/video0 (char 81:0, 0666) in vfsObj.
func (d *Device) Register(vfsObj *vfs.VirtualFilesystem) error {
	return vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, VideoMinor, d, &vfs.RegisterDeviceOptions{
		GroupName: "video",
		Pathname:  "video0",
		FilePerms: 0o666,
	})
}

// Open connects to the host video server, queries hardware codec capabilities,
// and returns a stateful V4L2 M2M decoder file description.
func (d *Device) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	v := &videoFD{
		dev:            d,
		outWidth:       1920,
		outHeight:      1080,
		outSizeImage:   defaultOutBufSz,
		capFourCC:      pixFmtNV12,
		capWidth:       1920,
		capHeight:      1080,
		capStrideY:     1920,
		capSizeImage:   calcFrameSize(pixFmtNV12, 1920, 1080),
		cropWidth:      1920,
		cropHeight:     1080,
		minCaptureBufs: 4,
		color:          colorMetaToV4L2(0, 0, 0, 1920, 1080),
	}
	client, err := dialVideoClient(d.socketPath, v)
	if err != nil {
		return nil, err
	}
	caps, err := client.queryCaps()
	if err != nil {
		client.close()
		return nil, err
	}
	if len(caps) == 0 {
		client.close()
		return nil, linuxerr.ENODEV
	}
	v.client = client
	v.caps = caps
	if fourcc, _, ok := codecIDToFourCC(caps[0].codecID); ok {
		v.outFourCC = fourcc
	} else {
		v.outFourCC = pixFmtH264
	}
	if err := v.file.Init(v, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		client.close()
		return nil, err
	}
	return &v.file, nil
}

type outputSlot struct {
	index      uint32
	mmapOffset uint64
	length     uint64
	obj        *mmapObject
	mapped     bool
	queued     bool
	sentHost   bool
	done       bool
	bytesUsed  uint32
	ptsUs      int64
	flags      uint32
	errStatus  int32
	sequence   uint32
}

type captureSlot struct {
	index       uint32
	mmapOffset  uint64
	length      uint64
	obj         *mmapObject
	mapped      bool
	queued      bool
	sentHost    bool
	done        bool
	bytesUsed   uint32
	ptsUs       int64
	flags       uint32
	sequence    uint32
	frameHandle uint32
	fenceFD     int
	cpuReady    bool
	strideY     uint32
	strideUV    uint32
	uvOffset    uint32
	width       uint32
	height      uint32
}

func (s *captureSlot) closeHostFDs() {
	if s.fenceFD >= 0 {
		_ = unix.Close(s.fenceFD)
		s.fenceFD = -1
	}
	s.frameHandle = 0
	s.cpuReady = false
}

type queuedV4L2Event struct {
	evType   uint32
	changes  uint32
	sequence uint32
	ts       time.Time
}

// videoFD is one open /dev/video0 stateful decoder instance.
//
// +stateify savable
type videoFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev *Device

	mu     sync.Mutex   `state:"nosave"`
	wq     waiter.Queue `state:"nosave"`
	client *videoClient `state:"nosave"`
	caps   []codecCap   `state:"nosave"`

	decoderCreated  bool          `state:"nosave"`
	creatingDecoder bool          `state:"nosave"`
	createDone      chan struct{} `state:"nosave"`
	streamingOutput bool          `state:"nosave"`
	streamingCap    bool          `state:"nosave"`
	captureMapped   bool          `state:"nosave"`
	draining        bool          `state:"nosave"`
	eosReached      bool          `state:"nosave"`
	lastBufSent     bool          `state:"nosave"`
	fatalErr        error         `state:"nosave"`

	outFourCC    uint32 `state:"nosave"`
	outWidth     uint32 `state:"nosave"`
	outHeight    uint32 `state:"nosave"`
	outSizeImage uint32 `state:"nosave"`

	capFourCC      uint32    `state:"nosave"`
	capWidth       uint32    `state:"nosave"`
	capHeight      uint32    `state:"nosave"`
	capStrideY     uint32    `state:"nosave"`
	capSizeImage   uint32    `state:"nosave"`
	cropLeft       uint32    `state:"nosave"`
	cropTop        uint32    `state:"nosave"`
	cropWidth      uint32    `state:"nosave"`
	cropHeight     uint32    `state:"nosave"`
	minCaptureBufs uint32    `state:"nosave"`
	color          v4l2Color `state:"nosave"`

	outSlots    []*outputSlot  `state:"nosave"`
	capSlots    []*captureSlot `state:"nosave"`
	doneOutput  []uint32       `state:"nosave"`
	doneCapture []uint32       `state:"nosave"`
	outSeq      uint32         `state:"nosave"`
	capSeq      uint32         `state:"nosave"`

	subSourceChange bool              `state:"nosave"`
	subEOS          bool              `state:"nosave"`
	eventSeq        uint32            `state:"nosave"`
	events          []queuedV4L2Event `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*videoFD)(nil)

func (v *videoFD) Release(ctx context.Context) {
	v.mu.Lock()
	client := v.client
	outSlots := v.outSlots
	capSlots := v.capSlots
	v.client = nil
	v.outSlots = nil
	v.capSlots = nil
	v.streamingOutput = false
	v.streamingCap = false
	v.decoderCreated = false
	v.mu.Unlock()

	if client != nil {
		_ = client.destroy()
		client.close()
	}
	for _, s := range outSlots {
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
	for _, s := range capSlots {
		s.closeHostFDs()
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
}

func (*videoFD) Epollable() bool { return true }

func (v *videoFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	v.mu.Lock()
	defer v.mu.Unlock()
	var ready waiter.EventMask
	if v.streamingOutput && len(v.doneOutput) > 0 {
		ready |= waiter.WritableEvents
	}
	if v.streamingCap && (len(v.doneCapture) > 0 || v.eosReached || v.fatalErr != nil) {
		ready |= waiter.ReadableEvents
	}
	if len(v.events) > 0 {
		ready |= waiter.EventPri
	}
	if v.fatalErr != nil {
		ready |= waiter.EventErr
	}
	return ready & mask
}

func (v *videoFD) EventRegister(e *waiter.Entry) error {
	v.wq.EventRegister(e)
	if ready := v.Readiness(e.Mask()); ready != 0 {
		v.wq.Notify(ready)
	}
	return nil
}

func (v *videoFD) EventUnregister(e *waiter.Entry) {
	v.wq.EventUnregister(e)
}

func (v *videoFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	v.mu.Lock()
	defer v.mu.Unlock()
	for _, s := range v.outSlots {
		if opts.Offset == s.mmapOffset {
			if opts.Length == 0 || opts.Length > s.obj.Aligned {
				return linuxerr.EINVAL
			}
			s.mapped = true
			s.obj.IncRef()
			opts.Offset = 0
			opts.MaxPerms = opts.MaxPerms.Intersect(hostarch.ReadWrite)
			opts.Mappable = s.obj
			opts.MappingIdentity = s.obj
			return nil
		}
	}
	for _, s := range v.capSlots {
		if opts.Offset == s.mmapOffset {
			if opts.Length == 0 || opts.Length > s.obj.Aligned {
				return linuxerr.EINVAL
			}
			s.mapped = true
			v.captureMapped = true
			s.obj.IncRef()
			opts.Offset = 0
			opts.MaxPerms = opts.MaxPerms.Intersect(hostarch.ReadWrite)
			opts.Mappable = s.obj
			opts.MappingIdentity = s.obj
			return nil
		}
	}
	return linuxerr.EINVAL
}

func (v *videoFD) onInputDone(bufIndex uint32, status int32) {
	v.mu.Lock()
	if int(bufIndex) < len(v.outSlots) {
		s := v.outSlots[bufIndex]
		if s.queued {
			s.queued = false
			s.sentHost = false
			s.done = true
			s.errStatus = status
			v.doneOutput = append(v.doneOutput, bufIndex)
			v.mu.Unlock()
			v.wq.Notify(waiter.WritableEvents)
			return
		}
	}
	v.mu.Unlock()
}

func (v *videoFD) onOutputReady(ev outputReadyEvent) {
	v.mu.Lock()
	if !v.streamingCap || int(ev.capIndex) >= len(v.capSlots) {
		v.mu.Unlock()
		if ev.fenceFD >= 0 {
			_ = unix.Close(ev.fenceFD)
		}
		return
	}
	s := v.capSlots[ev.capIndex]
	if !s.queued {
		v.mu.Unlock()
		if ev.fenceFD >= 0 {
			_ = unix.Close(ev.fenceFD)
		}
		return
	}
	s.closeHostFDs()
	s.fenceFD = ev.fenceFD
	s.frameHandle = ev.frameHandle
	s.ptsUs = ev.ptsUs
	s.flags = ev.flags
	s.strideY = ev.strideY
	s.strideUV = ev.strideUV
	s.uvOffset = ev.uvOffset
	s.width = ev.width
	s.height = ev.height
	s.cpuReady = s.mapped
	s.sequence = v.capSeq
	v.capSeq++
	if ev.width > 0 && ev.height > 0 {
		v.capWidth = ev.width
		v.capHeight = ev.height
		if ev.strideY > 0 {
			v.capStrideY = ev.strideY
		} else {
			v.capStrideY = ev.width
		}
		v.capSizeImage = calcFrameSize(v.capFourCC, v.capStrideY, v.capHeight)
		if ev.cropWidth > 0 && ev.cropHeight > 0 {
			v.cropLeft, v.cropTop = ev.cropLeft, ev.cropTop
			v.cropWidth, v.cropHeight = ev.cropWidth, ev.cropHeight
		}
		v.color = colorMetaToV4L2(ev.colorStd, ev.colorXfer, ev.colorRange, ev.width, ev.height)
	}
	frameBytes := uint32(min(uint64(ev.uvOffset)+uint64(ev.strideUV)*((uint64(ev.height)+1)/2), math.MaxUint32))
	if frameBytes == 0 {
		frameBytes = v.capSizeImage
	}
	if s.length > 0 && uint64(frameBytes) > s.length {
		frameBytes = uint32(s.length)
	}
	s.bytesUsed = frameBytes
	s.queued = false
	s.sentHost = false
	s.done = true
	v.doneCapture = append(v.doneCapture, ev.capIndex)
	v.mu.Unlock()
	v.wq.Notify(waiter.ReadableEvents)
}

func (v *videoFD) onSourceChange(ev sourceChangeEvent) {
	v.mu.Lock()
	prevW, prevH := v.capWidth, v.capHeight
	prevCropW, prevCropH := v.cropWidth, v.cropHeight
	if ev.width > 0 && ev.height > 0 {
		v.capWidth = ev.width
		v.capHeight = ev.height
		v.capStrideY = ev.width
		v.capSizeImage = calcFrameSize(v.capFourCC, v.capWidth, v.capHeight)
	}
	if ev.cropWidth > 0 && ev.cropHeight > 0 {
		v.cropLeft, v.cropTop = ev.cropLeft, ev.cropTop
		v.cropWidth, v.cropHeight = ev.cropWidth, ev.cropHeight
	} else {
		v.cropLeft, v.cropTop = 0, 0
		v.cropWidth, v.cropHeight = v.capWidth, v.capHeight
	}
	if ev.minCaptureBufs > 0 {
		v.minCaptureBufs = ev.minCaptureBufs
	}
	v.color = colorMetaToV4L2(ev.colorStd, ev.colorXfer, ev.colorRange, v.capWidth, v.capHeight)
	geometryChanged := v.capWidth != prevW || v.capHeight != prevH ||
		v.cropWidth != prevCropW || v.cropHeight != prevCropH ||
		len(v.capSlots) < int(v.minCaptureBufs)
	notify := false
	if v.subSourceChange && (!v.streamingCap || geometryChanged) {
		v.events = append(v.events, queuedV4L2Event{
			evType:   v4l2EventSourceChange,
			changes:  v4l2EventSrcChResolution,
			sequence: v.eventSeq,
			ts:       time.Now(),
		})
		v.eventSeq++
		notify = true
	}
	v.mu.Unlock()
	if notify {
		v.wq.Notify(waiter.EventPri)
	}
}

func (v *videoFD) onEOS() {
	v.mu.Lock()
	v.eosReached = true
	mask := waiter.ReadableEvents
	if v.subEOS {
		v.events = append(v.events, queuedV4L2Event{
			evType:   v4l2EventEOS,
			sequence: v.eventSeq,
			ts:       time.Now(),
		})
		v.eventSeq++
		mask |= waiter.EventPri
	}
	v.mu.Unlock()
	v.wq.Notify(mask)
}

func (v *videoFD) onFatalError(err error) {
	v.mu.Lock()
	if v.fatalErr == nil {
		v.fatalErr = err
	}
	v.mu.Unlock()
	v.wq.Notify(waiter.ReadableEvents | waiter.WritableEvents | waiter.EventErr)
}

func (v *videoFD) findCodecCap(fourcc uint32) (codecCap, bool) {
	cid, ok := fourCCToCodecID(fourcc)
	if !ok {
		return codecCap{}, false
	}
	for _, c := range v.caps {
		if c.codecID == cid {
			return c, true
		}
	}
	return codecCap{}, false
}

func (v *videoFD) supportsP010() bool {
	for _, c := range v.caps {
		if c.flags&codecFlag10BitP010 != 0 {
			return true
		}
	}
	return false
}

func calcFrameSizeChecked(fourcc, stride, height uint32) (uint32, bool) {
	if stride == 0 {
		stride = 16
	}
	if height == 0 {
		height = 16
	}
	yBytes := uint64(stride) * uint64(height)
	var bytes uint64
	if fourcc == pixFmtP010 {
		if yBytes > math.MaxUint64/3 {
			return 0, false
		}
		bytes = yBytes * 3
	} else {
		uvRowBytes := ((uint64(stride) + 1) / 2) * 2
		uvRows := (uint64(height) + 1) / 2
		uvBytes := uvRowBytes * uvRows
		if uvBytes > math.MaxUint64-yBytes {
			return 0, false
		}
		bytes = yBytes + uvBytes
	}
	if bytes > math.MaxUint32 {
		return 0, false
	}
	return uint32(bytes), true
}

func calcFrameSize(fourcc, stride, height uint32) uint32 {
	sz, ok := calcFrameSizeChecked(fourcc, stride, height)
	if !ok {
		return math.MaxUint32
	}
	return sz
}

func (v *videoFD) ensureDecoderLocked() error {
	for v.creatingDecoder {
		done := v.createDone
		v.mu.Unlock()
		<-done
		v.mu.Lock()
	}
	if v.decoderCreated {
		return nil
	}
	codec, ok := v.findCodecCap(v.outFourCC)
	if !ok {
		return linuxerr.EINVAL
	}
	poolSize := uint32(max(len(v.capSlots), 16))
	var flags uint32
	if v.captureMapped {
		flags |= videoCreateFlagCPUReadable
	}
	if v.capFourCC == pixFmtP010 {
		flags |= videoCreateFlag10Bit
	}
	w, h := v.outWidth, v.outHeight
	if w < 16 {
		w = 1920
	}
	if h < 16 {
		h = 1080
	}
	client := v.client
	if client == nil {
		return linuxerr.EPIPE
	}
	done := make(chan struct{})
	v.creatingDecoder = true
	v.createDone = done
	v.mu.Unlock()
	err := client.createDecoder(codec.codecID, w, h, poolSize, flags)
	v.mu.Lock()
	v.creatingDecoder = false
	v.createDone = nil
	close(done)
	if err != nil {
		return err
	}
	if v.client != client {
		return linuxerr.EPIPE
	}
	v.decoderCreated = true
	return nil
}

func (v *videoFD) nonBlocking() bool {
	return v.file.StatusFlags()&linux.O_NONBLOCK != 0
}

func (v *videoFD) waitForReady(t *kernel.Task, readyFn func() bool) error {
	for {
		if readyFn() {
			return nil
		}
		if v.nonBlocking() {
			return linuxerr.EAGAIN
		}
		e, ch := waiter.NewChannelEntry(waiter.ReadableEvents | waiter.WritableEvents | waiter.EventErr)
		v.wq.EventRegister(&e)
		if readyFn() {
			v.wq.EventUnregister(&e)
			return nil
		}
		v.mu.Unlock()
		err := t.Block(ch)
		v.mu.Lock()
		v.wq.EventUnregister(&e)
		if err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
}
