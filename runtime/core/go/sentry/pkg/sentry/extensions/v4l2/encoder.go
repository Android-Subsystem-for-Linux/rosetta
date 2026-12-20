//go:build linux || android

package v4l2

import (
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
	encoderCardName = "ASL Hardware Video Encoder"
	encoderBusInfo  = "platform:asl-video-enc"

	encDefaultBitrate = 4_000_000
	encMinBitrate     = 64_000
	encMaxBitrateFall = 100_000_000
	encMinOutputBufs  = 2
	encMinCaptureBufs = 4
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
}

// EncoderDevice registers /dev/video33 (char 81:33) in one Kernel's VFS and
// opens a dedicated CodecTrade hardware encoder session per open FD.
//
// +stateify savable
type EncoderDevice struct {
	socketPath string
	ensureHost EnsureHostFunc     `state:"nosave"`
	broker     *hostdev.AhbBroker `state:"nosave"`
}

var _ vfs.Device = (*EncoderDevice)(nil)

// NewEncoderDevice creates a virtual V4L2 M2M hardware encoder device (/dev/video33).
func NewEncoderDevice(socketPath string, ensureHost EnsureHostFunc, broker *hostdev.AhbBroker) *EncoderDevice {
	return &EncoderDevice{
		socketPath: socketPath,
		ensureHost: ensureHost,
		broker:     broker,
	}
}

// SysfsNode describes /dev/video33 for sysfs and udev database generation.
func (*EncoderDevice) SysfsNode() SysfsNode {
	return SysfsNode{
		Minor:   EncoderMinor,
		Name:    "video33",
		Product: encoderCardName,
	}
}

// Register installs /dev/video33 (char 81:33, 0666) in vfsObj.
func (d *EncoderDevice) Register(vfsObj *vfs.VirtualFilesystem) error {
	return vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, EncoderMinor, d, &vfs.RegisterDeviceOptions{
		GroupName: "video",
		Pathname:  "video33",
		FilePerms: 0o666,
	})
}

// Open connects to CodecTrade, queries H.264/HEVC hardware encoder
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
	if err := e.file.Init(e, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		client.close()
		return nil, err
	}
	return &e.file, nil
}

func newEncoderFD(d *EncoderDevice) *encoderFD {
	return &encoderFD{
		dev:           d,
		outFourCC:     pixFmtNV12,
		outMemory:     v4l2MemoryMmap,
		capSizeImage:  defaultOutBufSz,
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
		color:         colorMetaToV4L2(0, 0, 0, 1920, 1080),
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
	e.bitrate = min(encDefaultBitrate, e.maxBitrateLocked())
	if cap0.flags != 0 && cap0.flags&encCapFlagVBR == 0 && cap0.flags&encCapFlagCBR != 0 {
		e.bitrateMode = encBitrateModeCBR
	}
}

type encOutputSlot struct {
	index        uint32
	memory       uint32
	mmapOffset   uint64
	uvMmapOffset uint64
	length       uint64
	obj          *mmapObject
	registered   bool
	mapped       bool
	queued       bool
	sentHost     bool
	done         bool
	bytesUsed    uint32
	uvBytesUsed  uint32
	uvDataOffset uint32
	ptsUs        int64
	flags        uint32
	errStatus    int32
	sequence     uint32
	dmabufFDNum  int32
	dmabufFile   *vfs.FileDescription
	gpuBuf       hostdev.GpuExportableDmaBuf
}

type encCaptureSlot struct {
	index      uint32
	mmapOffset uint64
	length     uint64
	obj        *mmapObject
	registered bool
	mapped     bool
	queued     bool
	sentHost   bool
	done       bool
	bytesUsed  uint32
	ptsUs      int64
	flags      uint32
	sequence   uint32
}

// encoderFD is one open /dev/video33 hardware video encoder instance.
//
// +stateify savable
type encoderFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev *EncoderDevice

	mu     sync.Mutex   `state:"nosave"`
	wq     waiter.Queue `state:"nosave"`
	client *codecClient `state:"nosave"`
	caps   []encCap     `state:"nosave"`

	encoderCreated  bool          `state:"nosave"`
	creatingEncoder bool          `state:"nosave"`
	createDone      chan struct{} `state:"nosave"`
	streamingOutput bool          `state:"nosave"`
	streamingCap    bool          `state:"nosave"`
	draining        bool          `state:"nosave"`
	eosReached      bool          `state:"nosave"`
	lastBufSent     bool          `state:"nosave"`
	fatalErr        error         `state:"nosave"`

	outFourCC    uint32    `state:"nosave"`
	outWidth     uint32    `state:"nosave"`
	outHeight    uint32    `state:"nosave"`
	outStrideY   uint32    `state:"nosave"`
	outStrideUV  uint32    `state:"nosave"`
	outUVOffset  uint32    `state:"nosave"`
	outSizeImage uint32    `state:"nosave"`
	outMemory    uint32    `state:"nosave"`
	color        v4l2Color `state:"nosave"`

	capFourCC    uint32 `state:"nosave"`
	capWidth     uint32 `state:"nosave"`
	capHeight    uint32 `state:"nosave"`
	capSizeImage uint32 `state:"nosave"`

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

	outSlots    []*encOutputSlot  `state:"nosave"`
	capSlots    []*encCaptureSlot `state:"nosave"`
	doneOutput  []uint32          `state:"nosave"`
	doneCapture []uint32          `state:"nosave"`
	outSeq      uint32            `state:"nosave"`
	capSeq      uint32            `state:"nosave"`
	events      v4l2EventQueue    `state:"nosave"`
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
	e.encoderCreated = false
	e.mu.Unlock()

	if client != nil {
		_ = client.destroyEnc()
		client.close()
	}
	for _, s := range outSlots {
		if s.dmabufFile != nil {
			s.dmabufFile.DecRef(ctx)
		}
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
	for _, s := range capSlots {
		if s.obj != nil {
			s.obj.DecRef(ctx)
		}
	}
}

func (*encoderFD) Epollable() bool { return true }

func (e *encoderFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	e.mu.Lock()
	defer e.mu.Unlock()
	var ready waiter.EventMask
	if e.streamingOutput && len(e.doneOutput) > 0 {
		ready |= waiter.WritableEvents
	}
	if e.streamingCap && (len(e.doneCapture) > 0 || e.eosReached || e.fatalErr != nil) {
		ready |= waiter.ReadableEvents
	}
	if len(e.events.events) > 0 {
		ready |= waiter.EventPri
	}
	if e.fatalErr != nil {
		ready |= waiter.EventErr
	}
	return ready & mask
}

func (e *encoderFD) EventRegister(entry *waiter.Entry) error {
	e.wq.EventRegister(entry)
	if ready := e.Readiness(entry.Mask()); ready != 0 {
		e.wq.Notify(ready)
	}
	return nil
}

func (e *encoderFD) EventUnregister(entry *waiter.Entry) { e.wq.EventUnregister(entry) }

func (e *encoderFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	for _, s := range e.outSlots {
		if s.obj == nil {
			continue
		}
		if opts.Offset == s.mmapOffset {
			if err := configureSlotMMap(opts, s.obj, 0); err != nil {
				return err
			}
			s.mapped = true
			return nil
		}
		if s.uvMmapOffset > 0 && opts.Offset == s.mmapOffset+s.uvMmapOffset {
			if err := configureSlotMMap(opts, s.obj, s.uvMmapOffset); err != nil {
				return err
			}
			s.mapped = true
			return nil
		}
	}
	for _, s := range e.capSlots {
		if opts.Offset == s.mmapOffset {
			if err := configureSlotMMap(opts, s.obj, 0); err != nil {
				return err
			}
			s.mapped = true
			return nil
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

func (e *encoderFD) onEOS() {
	e.mu.Lock()
	e.eosReached = true
	mask := waiter.ReadableEvents
	if e.events.push(v4l2EventEOS, 0) {
		mask |= waiter.EventPri
	}
	e.mu.Unlock()
	e.wq.Notify(mask)
}

func (e *encoderFD) onFatalError(err error) {
	e.mu.Lock()
	if e.fatalErr == nil {
		e.fatalErr = err
	}
	e.mu.Unlock()
	e.wq.Notify(waiter.ReadableEvents | waiter.WritableEvents | waiter.EventErr)
}

func (e *encoderFD) activeCapLocked() encCap {
	if cid, ok := fourCCToCodecID(e.capFourCC); ok {
		for _, c := range e.caps {
			if c.codecID == cid {
				return c
			}
		}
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

func (e *encoderFD) nonBlocking() bool {
	return e.file.StatusFlags()&linux.O_NONBLOCK != 0
}
