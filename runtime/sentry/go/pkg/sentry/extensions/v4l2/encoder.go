//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	encoderCardName = "ASL Hardware Video Encoder"
	encoderBusInfo  = "platform:asl-video-enc"

	encDefaultBitrate = 4_000_000
	encMinBitrate     = 64_000
	encMaxBitrateFall = 100_000_000
	encMinOutputBufs  = 2
	// Cover hardware output delay plus multi-threaded FFmpeg encoder-to-muxer packet FIFO
	// headroom so default `h264_v4l2m2m`/`hevc_v4l2m2m` runs never starve capture slots.
	encMinCaptureBufs = 16
)

type encRawFmtDesc struct {
	fourcc uint32
	desc   string
	mplane bool
}

var encInputFormats = []encRawFmtDesc{
	{fourcc: pixFmtNV12, desc: "Y/UV 4:2:0"},
	{fourcc: pixFmtNV12M, desc: "Y/UV 4:2:0 (N-C)", mplane: true},
	{fourcc: pixFmtABGR32, desc: "32-bit BGRA 8-8-8-8"},
	{fourcc: pixFmtXBGR32, desc: "32-bit BGRX 8-8-8-8"},
	{fourcc: pixFmtARGB32, desc: "32-bit ARGB 8-8-8-8"},
	{fourcc: pixFmtXRGB32, desc: "32-bit XRGB 8-8-8-8"},
	{fourcc: pixFmtRGBA32, desc: "32-bit RGBA 8-8-8-8"},
	{fourcc: pixFmtRGBX32, desc: "32-bit RGBX 8-8-8-8"},
}

// EncoderDevice registers /dev/video33 (char 81:33) in one Kernel's VFS and
// opens a dedicated CodecService hardware encoder session per open FD.
//
// +stateify savable
type EncoderDevice struct {
	deviceBase
}

var _ vfs.Device = (*EncoderDevice)(nil)

// NewEncoderDevice creates a virtual V4L2 M2M hardware encoder device (/dev/video33).
func NewEncoderDevice(socketPath string, ensureHost EnsureHostFunc, broker *hostdev.AhbBroker) *EncoderDevice {
	return &EncoderDevice{
		deviceBase: deviceBase{
			socketPath: socketPath,
			minor:      EncoderMinor,
			ensureHost: ensureHost,
			broker:     broker,
		},
	}
}

// SysfsNode describes /dev/video33 for sysfs and udev database generation.
func (d *EncoderDevice) SysfsNode() SysfsNode {
	return d.sysfsNode(encoderCardName, false)
}

// Register installs /dev/video33 (char 81:33, 0666) in vfsObj.
func (d *EncoderDevice) Register(vfsObj *vfs.VirtualFilesystem) error {
	return d.register(vfsObj, d)
}

// Open connects to CodecService, queries H.264/HEVC hardware encoder
// capabilities, and returns a stateful V4L2 M2M encoder file description.
func (d *EncoderDevice) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	e := newEncoderFD(d)
	client, err := dialCodecClient(ctx, d.socketPath, d.ensureHost, d.broker, nil, e)
	if err != nil {
		return nil, err
	}
	rawCaps, err := client.queryEncCaps(ctx)
	if err != nil {
		client.close()
		return nil, err
	}
	caps := filterSupportedEncCaps(rawCaps)
	if len(caps) == 0 {
		client.close()
		return nil, linuxerr.ENODEV
	}
	e.client = client
	e.caps = caps
	e.initFromCap(caps[0])
	if err := e.initFile(ctx, e, mnt, dentry, opts.Flags); err != nil {
		client.close()
		return nil, err
	}
	return &e.file, nil
}

func newEncoderFD(d *EncoderDevice) *encoderFD {
	return &encoderFD{
		m2mFDBase: m2mFDBase{
			outFourCC:    pixFmtNV12,
			capSizeImage: defaultOutBufSz,
		},
		dev:           d,
		outMemory:     v4l2MemoryMmap,
		tpfNum:        1,
		tpfDen:        30,
		bitrate:       encDefaultBitrate,
		bitrateMode:   encBitrateModeVBR,
		gopSize:       30,
		prependSPSPPS: 1,
		h264Profile:   4,  // High
		h264Level:     12, // 4.1
		hevcProfile:   0,  // Main
		hevcLevel:     6,  // 4.1
	}
}

func (e *encoderFD) initFromCap(cap0 encCap) {
	if fourcc, _, ok := codecIDToFourCC(cap0.codecID); ok {
		e.capFourCC = fourcc
	} else {
		e.capFourCC = pixFmtH264
	}
	w, h := clampAlignDims(1920, 1080, cap0.minWidth, cap0.maxWidth, cap0.widthAlign, cap0.minHeight, cap0.maxHeight, cap0.heightAlign)
	e.outWidth, e.outHeight = w, h
	e.outStrideY = defaultBytesPerLine(e.outFourCC, w)
	e.outStrideUV = ((w + 1) / 2) * 2
	e.outUVOffset = e.outStrideY * h
	e.outSizeImage = calcFrameSize(e.outFourCC, w, h)
	e.capWidth, e.capHeight = w, h
	// Keep colorspace at V4L2_COLORSPACE_DEFAULT until S_FMT(OUTPUT) configures the stream so
	// callers that read G_FMT before S_FMT (e.g. FFmpeg v4l2_m2m_enc) do not echo HD REC709 into
	// SD formats.
	e.color = v4l2Color{}
	e.bitrate = min(encDefaultBitrate, e.maxBitrateLocked())
	if cap0.flags != 0 && cap0.flags&encCapFlagVBR == 0 && cap0.flags&encCapFlagCBR != 0 {
		e.bitrateMode = encBitrateModeCBR
	}
}

type encOutputSlot struct {
	queueSlot
	memory       uint32
	uvMmapOffset uint64
	registered   bool
	uvBytesUsed  uint32
	uvDataOffset uint32
	ptsUs        int64
	flags        uint32
	errStatus    int32
	dmabufFDNum  int32
	dmabufFile   *vfs.FileDescription
	gpuBuf       hostdev.GpuExportableDmaBuf
}

type encCaptureSlot struct {
	queueSlot
	registered bool
	ptsUs      int64
	flags      uint32
}

// encoderFD is one open /dev/video33 hardware video encoder instance.
//
// +stateify savable
type encoderFD struct {
	m2mFDBase

	dev *EncoderDevice

	caps []encCap `state:"nosave"`

	outStrideY  uint32 `state:"nosave"`
	outStrideUV uint32 `state:"nosave"`
	outUVOffset uint32 `state:"nosave"`
	outMemory   uint32 `state:"nosave"`

	tpfNum         uint32 `state:"nosave"`
	tpfDen         uint32 `state:"nosave"`
	bitrate        uint32 `state:"nosave"`
	bitrateMode    uint32 `state:"nosave"`
	gopSize        uint32 `state:"nosave"`
	headerMode     uint32 `state:"nosave"`
	prependSPSPPS  uint32 `state:"nosave"`
	h264Profile    uint32 `state:"nosave"`
	h264Level      uint32 `state:"nosave"`
	hevcProfile    uint32 `state:"nosave"`
	hevcLevel      uint32 `state:"nosave"`
	pendingForceKF bool   `state:"nosave"`

	outSlots []*encOutputSlot  `state:"nosave"`
	capSlots []*encCaptureSlot `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*encoderFD)(nil)

func (e *encoderFD) consumerKey() string { return codecProducerKey(e.dev.socketPath) }

func (e *encoderFD) Release(ctx context.Context) {
	e.mu.Lock()
	client := e.client
	outSlots := e.outSlots
	capSlots := e.capSlots
	e.client = nil
	e.outSlots = nil
	e.capSlots = nil
	e.streamingOutput = false
	e.streamingCap = false
	e.sessionCreated = false
	e.mu.Unlock()

	if client != nil {
		_ = client.destroyEnc()
		client.close()
	}
	for _, s := range outSlots {
		if s.dmabufFile != nil {
			s.dmabufFile.DecRef(ctx)
		}
		s.decRefObj(ctx)
	}
	for _, s := range capSlots {
		s.decRefObj(ctx)
	}
}

func (e *encoderFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	for _, s := range e.outSlots {
		if s.obj == nil {
			continue
		}
		if opts.Offset == s.mmapOffset {
			return s.configureMMap(opts, 0)
		}
		if s.uvMmapOffset > 0 && opts.Offset == s.mmapOffset+s.uvMmapOffset {
			return s.configureMMap(opts, s.uvMmapOffset)
		}
	}
	for _, s := range e.capSlots {
		if opts.Offset == s.mmapOffset {
			return s.configureMMap(opts, 0)
		}
	}
	return linuxerr.EINVAL
}

func (e *encoderFD) onEncInputDone(bufIndex uint32, status int32, releaseFenceFD int) {
	var gpuBuf hostdev.GpuExportableDmaBuf
	var dmabufFile *vfs.FileDescription
	notify := false

	e.mu.Lock()
	if int(bufIndex) < len(e.outSlots) {
		s := e.outSlots[bufIndex]
		if s.queued {
			gpuBuf = s.gpuBuf
			dmabufFile = s.dmabufFile
			s.gpuBuf = nil
			s.dmabufFile = nil
			s.queued = false
			s.sentHost = false
			s.done = true
			s.errStatus = status
			e.doneOutput = append(e.doneOutput, bufIndex)
			notify = true
		}
	}
	e.mu.Unlock()

	if releaseFenceFD >= 0 {
		if gpuBuf != nil {
			_ = gpuBuf.ImportReadReleaseFenceFD(releaseFenceFD)
		} else {
			_ = unix.Close(releaseFenceFD)
		}
	}
	if dmabufFile != nil {
		dmabufFile.DecRef(context.Background())
	}
	if notify {
		e.wq.Notify(waiter.WritableEvents)
	}
}

func (e *encoderFD) onEncOutputReady(ev encOutputReadyEvent) {
	e.mu.Lock()
	if !e.streamingCap || int(ev.capIndex) >= len(e.capSlots) {
		e.mu.Unlock()
		return
	}
	s := e.capSlots[ev.capIndex]
	if !s.queued {
		e.mu.Unlock()
		return
	}
	bytesUsed := ev.bytesUsed
	if s.length > 0 && uint64(bytesUsed) > s.length {
		bytesUsed = uint32(s.length)
	}
	s.bytesUsed = bytesUsed
	s.ptsUs = ev.ptsUs
	s.flags = ev.flags
	s.sequence = e.capSeq
	e.capSeq++
	s.queued = false
	s.sentHost = false
	s.done = true
	e.doneCapture = append(e.doneCapture, ev.capIndex)
	mask := waiter.ReadableEvents
	if ev.flags&encOutputFlagEOS != 0 {
		e.eosReached = true
		if e.events.push(v4l2EventEOS, 0) {
			mask |= waiter.EventPri
		}
	}
	e.mu.Unlock()
	e.wq.Notify(mask)
}

func (e *encoderFD) activeCapLocked() encCap {
	if c, ok := e.findEncCapLocked(e.capFourCC); ok {
		return c
	}
	return e.caps[0]
}

func (e *encoderFD) findEncCapLocked(fourcc uint32) (encCap, bool) {
	cid, ok := fourCCToCodecID(fourcc)
	if !ok {
		return encCap{}, false
	}
	for _, c := range e.caps {
		if c.codecID == cid {
			return c, true
		}
	}
	return encCap{}, false
}

func (e *encoderFD) maxBitrateLocked() uint32 {
	if cap0 := e.activeCapLocked(); cap0.maxBitrate >= encMinBitrate {
		return cap0.maxBitrate
	}
	return encMaxBitrateFall
}

func (e *encoderFD) fpsWireLocked() (fpsNum, fpsDen uint32) {
	// V4L2 timeperframe is seconds/frame (tpfNum/tpfDen); wire FPS is frames/second.
	if e.tpfNum == 0 || e.tpfDen == 0 {
		return 30, 1
	}
	return e.tpfDen, e.tpfNum
}
