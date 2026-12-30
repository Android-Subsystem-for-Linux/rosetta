//go:build linux || android

package v4l2

import (
	"math"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	codecDriverName = "asl_video"
	decoderCardName = "ASL Hardware Video Decoder"
	decoderBusInfo  = "platform:asl-video"
)

// DecoderDevice registers /dev/video32 (char 81:32) in one Kernel's VFS and
// opens a dedicated CodecService decoder session per open file description.
//
// +stateify savable
type DecoderDevice struct {
	deviceBase
}

var _ vfs.Device = (*DecoderDevice)(nil)

// NewDecoderDevice creates a virtual V4L2 M2M stateful decoder device (/dev/video32).
func NewDecoderDevice(socketPath string, ensureHost EnsureHostFunc, broker *hostdev.AhbBroker) *DecoderDevice {
	return &DecoderDevice{
		deviceBase: deviceBase{
			socketPath: socketPath,
			minor:      DecoderMinor,
			ensureHost: ensureHost,
			broker:     broker,
		},
	}
}

// SysfsNode describes /dev/video32 for sysfs and udev database generation.
func (d *DecoderDevice) SysfsNode() SysfsNode {
	return d.sysfsNode(decoderCardName, false)
}

// Register installs /dev/video32 (char 81:32, 0666) in vfsObj.
func (d *DecoderDevice) Register(vfsObj *vfs.VirtualFilesystem) error {
	return d.register(vfsObj, d)
}

func newVideoFD(d *DecoderDevice) *videoFD {
	return &videoFD{
		m2mFDBase: m2mFDBase{
			allowSourceChange: true,
			outWidth:          1920,
			outHeight:         1080,
			outSizeImage:      defaultOutBufSz,
			capFourCC:         pixFmtNV12,
			capWidth:          1920,
			capHeight:         1080,
			capSizeImage:      calcFrameSize(pixFmtNV12, 1920, 1080),
			// Keep V4L2_COLORSPACE_DEFAULT until SourceChange/OutputReady so probing /dev/video32
			// before /dev/video33 (e.g. FFmpeg v4l2_m2m_enc) does not stamp REC709 into a reused
			// v4l2_format struct.
			color: v4l2Color{},
		},
		dev:            d,
		capStrideY:     1920,
		cropWidth:      1920,
		cropHeight:     1080,
		minCaptureBufs: 4,
	}
}

// Open connects to CodecService, queries hardware decoder capabilities, and
// returns a stateful V4L2 M2M decoder file description.
func (d *DecoderDevice) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	v := newVideoFD(d)
	client, err := dialCodecClient(ctx, d.socketPath, d.ensureHost, d.broker, v, nil)
	if err != nil {
		return nil, err
	}
	caps, err := client.queryCaps(ctx)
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
	if err := v.initFile(ctx, v, mnt, dentry, opts.Flags); err != nil {
		client.close()
		return nil, err
	}
	return &v.file, nil
}

type outputSlot struct {
	queueSlot
	dataOffset uint32
	ptsUs      int64
	flags      uint32
	errStatus  int32
}

type captureSlot struct {
	queueSlot
	ptsUs       int64
	flags       uint32
	frameHandle uint32
	poolID      uint64
	bufID       uint64
	generation  uint64
	fourcc      uint32
	fenceFD     int
	cpuReady    bool
	strideY     uint32
	strideUV    uint32
	uvOffset    uint32
	width       uint32
	height      uint32
}

func (s *captureSlot) closeHostFDs() {
	closeOptFD(&s.fenceFD)
	s.frameHandle = 0
	s.poolID = 0
	s.bufID = 0
	s.generation = 0
	s.cpuReady = false
}

// videoFD is one open /dev/video32 stateful decoder instance.
//
// +stateify savable
type videoFD struct {
	m2mFDBase

	dev *DecoderDevice

	caps           []codecCap     `state:"nosave"`
	captureMapped  bool           `state:"nosave"`
	capStrideY     uint32         `state:"nosave"`
	cropLeft       uint32         `state:"nosave"`
	cropTop        uint32         `state:"nosave"`
	cropWidth      uint32         `state:"nosave"`
	cropHeight     uint32         `state:"nosave"`
	minCaptureBufs uint32         `state:"nosave"`
	outSlots       []*outputSlot  `state:"nosave"`
	capSlots       []*captureSlot `state:"nosave"`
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
	v.sessionCreated = false
	v.mu.Unlock()

	if client != nil {
		_ = client.destroy()
		client.close()
	}
	for _, s := range outSlots {
		s.decRefObj(ctx)
	}
	for _, s := range capSlots {
		s.closeHostFDs()
		s.decRefObj(ctx)
	}
}

func (v *videoFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	v.mu.Lock()
	defer v.mu.Unlock()
	for _, s := range v.outSlots {
		if opts.Offset == s.mmapOffset {
			return s.configureMMap(opts, 0)
		}
	}
	for _, s := range v.capSlots {
		if opts.Offset == s.mmapOffset {
			if err := s.configureMMap(opts, 0); err != nil {
				return err
			}
			v.captureMapped = true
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
		closeOptFD(&ev.fenceFD)
		return
	}
	s := v.capSlots[ev.capIndex]
	if !s.queued {
		v.mu.Unlock()
		closeOptFD(&ev.fenceFD)
		return
	}
	s.closeHostFDs()
	s.fenceFD = ev.fenceFD
	s.frameHandle = ev.frameHandle
	s.poolID = ev.poolID
	s.bufID = ev.bufID
	s.generation = ev.generation
	s.fourcc = ev.fourcc
	if s.fourcc == 0 {
		s.fourcc = v.capFourCC
	}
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
	v.applyOutputGeometryLocked(ev)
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

func (v *videoFD) applyOutputGeometryLocked(ev outputReadyEvent) {
	if ev.width == 0 || ev.height == 0 {
		return
	}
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
	notify := (!v.streamingCap || geometryChanged) && v.events.push(v4l2EventSourceChange, v4l2EventSrcChResolution)
	v.mu.Unlock()
	if notify {
		v.wq.Notify(waiter.EventPri)
	}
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

func (v *videoFD) ensureDecoderLocked() error {
	return v.ensureSessionLocked(func() (func(*codecClient) error, error) {
		codec, ok := v.findCodecCap(v.outFourCC)
		if !ok {
			return nil, linuxerr.EINVAL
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
		return func(c *codecClient) error {
			return c.createDecoder(codec.codecID, w, h, poolSize, flags)
		}, nil
	})
}

func (v *videoFD) destroyDecoderLocked() {
	v.destroySessionLocked(nil, (*codecClient).destroy)
}
