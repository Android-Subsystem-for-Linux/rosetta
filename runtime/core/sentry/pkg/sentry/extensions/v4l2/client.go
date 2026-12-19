//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

const (
	codecObjectPath = dbus.ObjectPath("/dev/asl/Codec")

	codecH264 = 1
	codecHEVC = 2
	codecVP8  = 3
	codecVP9  = 4
	codecAV1  = 5

	pixfmtNV12   = 1
	pixfmtNV12M  = 3
	pixfmtABGR32 = 4
	pixfmtXBGR32 = 5
	pixfmtARGB32 = 6
	pixfmtXRGB32 = 7

	codecFlag10BitP010 = 1 << 0

	encCapFlagCBR = 1 << 0
	encCapFlagVBR = 1 << 1

	encInputKindMemfd      = 0
	encInputKindLocalFrame = 1
	encInputKindAhbPool    = 2

	encBitrateModeVBR = 0
	encBitrateModeCBR = 1

	encInputFlagForceKeyframe = 1 << 0
	encInputFlagHasFence      = 1 << 1

	encOutputFlagKeyframe = 1 << 0
	encOutputFlagEOS      = 1 << 2

	encParamBitrate       = 1 << 0
	encParamForceKeyframe = 1 << 1
	encParamFPS           = 1 << 2

	videoCreateFlagCPUReadable = 1 << 0
	videoCreateFlag10Bit       = 1 << 1

	videoInputFlagKeyframe = 1 << 0

	colorStdBT709     = 1
	colorStdBT601PAL  = 2
	colorStdBT601NTSC = 4
	colorStdBT2020    = 6

	colorXferLinear   = 1
	colorXferSDRVideo = 3
	colorXferST2084   = 6
	colorXferHLG      = 7

	colorRangeFull    = 1
	colorRangeLimited = 2
)

// EnsureHostFunc wakes or restarts an on-demand host singleton Trade when
// dialing its Unix socket fails with ENOENT or ECONNREFUSED.
type EnsureHostFunc func(ctx stdcontext.Context) error

// CodecProbeResult reports hardware decoder and encoder availability on CodecTrade.
type CodecProbeResult struct {
	HasDecoder bool
	HasEncoder bool
}

type codecCap struct {
	codecID   uint32
	maxWidth  uint32
	maxHeight uint32
	flags     uint32
}

type encCap struct {
	codecID     uint32
	maxWidth    uint32
	maxHeight   uint32
	minWidth    uint32
	minHeight   uint32
	widthAlign  uint32
	heightAlign uint32
	maxBitrate  uint32
	maxFPS      uint32
	flags       uint32
}

type outputReadyEvent struct {
	capIndex    uint32
	frameHandle uint32
	width       uint32
	height      uint32
	strideY     uint32
	strideUV    uint32
	uvOffset    uint32
	fourcc      uint32
	ptsUs       int64
	flags       uint32
	cropLeft    uint32
	cropTop     uint32
	cropWidth   uint32
	cropHeight  uint32
	colorStd    uint32
	colorXfer   uint32
	colorRange  uint32
	fenceFD     int
	poolID      uint64
	bufID       uint64
	generation  uint64
}

type sourceChangeEvent struct {
	width          uint32
	height         uint32
	cropLeft       uint32
	cropTop        uint32
	cropWidth      uint32
	cropHeight     uint32
	fourcc         uint32
	colorStd       uint32
	colorXfer      uint32
	colorRange     uint32
	minCaptureBufs uint32
}

type encOutputReadyEvent struct {
	capIndex  uint32
	bytesUsed uint32
	flags     uint32
	ptsUs     int64
}

type videoEventSink interface {
	onInputDone(bufIndex uint32, status int32)
	onOutputReady(ev outputReadyEvent)
	onSourceChange(ev sourceChangeEvent)
	onEOS()
	onFatalError(err error)
}

type encEventSink interface {
	onEncInputDone(bufIndex uint32, status int32, releaseFenceFD int)
	onEncOutputReady(ev encOutputReadyEvent)
	onEOS()
	onFatalError(err error)
}

// codecClient manages one P2P D-Bus connection to CodecTrade's
// <dataDir>/run/codec/video server (used by both /dev/video32 and /dev/video33).
type codecClient struct {
	conn    *dbus.Conn
	proxy   *Codec1
	decSink videoEventSink
	encSink encEventSink
	closing atomic.Bool
}

func dialCodecClient(
	ctx stdcontext.Context,
	socketPath string,
	ensureHost EnsureHostFunc,
	broker *hostdev.AhbBroker,
	decSink videoEventSink,
	encSink encEventSink,
) (*codecClient, error) {
	var heal hostdev.EnsureHostFunc
	if ensureHost != nil {
		heal = func(hctx stdcontext.Context) error {
			if err := ensureHost(hctx); err != nil {
				return err
			}
			if broker != nil {
				broker.InvalidateKey(codecProducerKey(socketPath))
			}
			return nil
		}
	}
	conn, err := hostdev.DialP2pDbus(stdcontext.Background(), socketPath, heal)
	if err != nil {
		return nil, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	_ = ctx
	c := &codecClient{
		conn:    conn,
		proxy:   NewCodec1(conn.Object(InterfaceCodec1, codecObjectPath)),
		decSink: decSink,
		encSink: encSink,
	}
	if decSink != nil || encSink != nil {
		sigCh := make(chan *dbus.Signal, 64)
		conn.Signal(sigCh)
		go c.signalLoop(sigCh)
	}
	return c, nil
}

// ProbeCodec queries CodecTrade for decoder and encoder capabilities.
// Returning empty caps when the host exposes 0 codecs is not an error.
func ProbeCodec(ctx stdcontext.Context, socketPath string, ensureHost EnsureHostFunc) (CodecProbeResult, error) {
	client, err := dialCodecClient(ctx, socketPath, ensureHost, nil, nil, nil)
	if err != nil {
		return CodecProbeResult{}, err
	}
	defer client.close()

	decCaps, err := client.queryCaps()
	if err != nil {
		return CodecProbeResult{}, err
	}
	encCaps, err := client.queryEncCaps()
	if err != nil {
		return CodecProbeResult{}, err
	}
	return CodecProbeResult{
		HasDecoder: len(decCaps) > 0,
		HasEncoder: len(filterSupportedEncCaps(encCaps)) > 0,
	}, nil
}

func filterSupportedEncCaps(raw []encCap) []encCap {
	out := make([]encCap, 0, len(raw))
	for _, c := range raw {
		if c.codecID == codecH264 || c.codecID == codecHEVC {
			out = append(out, c)
		}
	}
	return out
}

func (c *codecClient) close() {
	c.closing.Store(true)
	_ = c.conn.Close()
}

func (c *codecClient) signalLoop(sigCh <-chan *dbus.Signal) {
	for sig := range sigCh {
		parsed, err := LookupSignal(sig)
		if err != nil {
			continue
		}
		c.dispatchSignal(parsed)
	}
	if !c.closing.Load() {
		c.notifyFatal(linuxerr.EPIPE)
	}
}

func (c *codecClient) dispatchSignal(parsed Signal) {
	switch ev := parsed.(type) {
	case *Codec1InputDoneSignal:
		if c.decSink != nil {
			c.decSink.onInputDone(ev.Body.BufIndex, ev.Body.Status)
		}
	case *Codec1OutputReadySignal:
		c.dispatchOutputReady(ev.Body)
	case *Codec1SourceChangeSignal:
		if c.decSink != nil {
			c.decSink.onSourceChange(sourceChangeEvent{
				width:          ev.Body.Width,
				height:         ev.Body.Height,
				cropLeft:       ev.Body.CropLeft,
				cropTop:        ev.Body.CropTop,
				cropWidth:      ev.Body.CropWidth,
				cropHeight:     ev.Body.CropHeight,
				fourcc:         ev.Body.Fourcc,
				colorStd:       ev.Body.ColorStandard,
				colorXfer:      ev.Body.ColorTransfer,
				colorRange:     ev.Body.ColorRange,
				minCaptureBufs: ev.Body.MinCaptureBufs,
			})
		}
	case *Codec1EncInputDoneSignal:
		c.dispatchEncInputDone(ev.Body)
	case *Codec1EncOutputReadySignal:
		if c.encSink != nil {
			c.encSink.onEncOutputReady(encOutputReadyEvent{
				capIndex:  ev.Body.CapIndex,
				bytesUsed: ev.Body.BytesUsed,
				flags:     ev.Body.Flags,
				ptsUs:     ev.Body.PtsUs,
			})
		}
	case *Codec1EosSignal:
		if c.decSink != nil {
			c.decSink.onEOS()
		}
		if c.encSink != nil {
			c.encSink.onEOS()
		}
	case *Codec1ErrorSignal:
		c.notifyFatal(hostdev.DbusErrToLinux(dbus.Error{Name: ev.Body.ErrorName}, linuxerr.EIO))
	}
}

func (c *codecClient) notifyFatal(err error) {
	if c.decSink != nil {
		c.decSink.onFatalError(err)
	}
	if c.encSink != nil {
		c.encSink.onFatalError(err)
	}
}

func (c *codecClient) dispatchOutputReady(body *Codec1OutputReadySignalBody) {
	fenceFD, err := hostdev.TakeOptUnixFD(body.Fence)
	if c.decSink == nil || err != nil || len(body.Dims) < 5 || len(body.Crop) < 4 || len(body.Color) < 3 || len(body.Ahb) < 3 {
		if fenceFD >= 0 {
			hostdev.CloseFDs([]int{fenceFD})
		}
		return
	}
	c.decSink.onOutputReady(outputReadyEvent{
		capIndex:    body.CapIndex,
		frameHandle: body.FrameHandle,
		width:       body.Dims[0],
		height:      body.Dims[1],
		strideY:     body.Dims[2],
		strideUV:    body.Dims[3],
		uvOffset:    body.Dims[4],
		fourcc:      body.Fourcc,
		ptsUs:       body.PtsUs,
		flags:       body.Flags,
		cropLeft:    body.Crop[0],
		cropTop:     body.Crop[1],
		cropWidth:   body.Crop[2],
		cropHeight:  body.Crop[3],
		colorStd:    body.Color[0],
		colorXfer:   body.Color[1],
		colorRange:  body.Color[2],
		fenceFD:     fenceFD,
		poolID:      body.Ahb[0],
		bufID:       body.Ahb[1],
		generation:  body.Ahb[2],
	})
}

func (c *codecClient) dispatchEncInputDone(body *Codec1EncInputDoneSignalBody) {
	fenceFD, err := hostdev.TakeOptUnixFD(body.ReleaseFence)
	if c.encSink == nil || err != nil {
		if fenceFD >= 0 {
			hostdev.CloseFDs([]int{fenceFD})
		}
		return
	}
	c.encSink.onEncInputDone(body.BufIndex, body.Status, fenceFD)
}

func (c *codecClient) queryCaps() ([]codecCap, error) {
	raw, err := c.proxy.QueryCaps(stdcontext.Background())
	if err != nil {
		return nil, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	caps := make([]codecCap, 0, len(raw))
	for _, r := range raw {
		caps = append(caps, codecCap{
			codecID:   r.V0,
			maxWidth:  r.V1,
			maxHeight: r.V2,
			flags:     r.V3,
		})
	}
	return caps, nil
}

func (c *codecClient) createDecoder(codecID, width, height, poolSize, flags uint32) error {
	if err := c.proxy.Create(stdcontext.Background(), codecID, width, height, poolSize, flags); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) queueInput(bufIndex, offset, length, flags uint32, ptsUs int64, memfd int) error {
	if err := c.proxy.QueueInput(
		stdcontext.Background(),
		bufIndex,
		offset,
		length,
		flags,
		ptsUs,
		hostdev.OptUnixFD(memfd),
	); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) queueCapture(capIndex uint32, cpuMemfd int) error {
	if err := c.proxy.QueueCapture(stdcontext.Background(), capIndex, hostdev.OptUnixFD(cpuMemfd)); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) releaseCapture(capIndex uint32) {
	_ = c.proxy.ReleaseCapture(stdcontext.Background(), capIndex)
}

func (c *codecClient) flush() error {
	if err := c.proxy.Flush(stdcontext.Background()); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) drain() error {
	if err := c.proxy.Drain(stdcontext.Background()); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) destroy() error {
	if err := c.proxy.Destroy(stdcontext.Background()); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) readFrame(frameHandle uint32, dstFD int) error {
	if err := c.proxy.ReadFrame(stdcontext.Background(), frameHandle, dbus.UnixFD(dstFD)); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return nil
}

func (c *codecClient) attachAhbConsumer(ctrlFD, sideFD int) (uint64, error) {
	peerID, err := c.proxy.AttachAhbConsumer(stdcontext.Background(), dbus.UnixFD(ctrlFD), dbus.UnixFD(sideFD))
	if err != nil {
		return 0, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return peerID, nil
}

func (c *codecClient) attachAhbProducer(ctrlFD, sideFD int) (uint64, error) {
	peerID, err := c.proxy.AttachAhbProducer(stdcontext.Background(), dbus.UnixFD(ctrlFD), dbus.UnixFD(sideFD))
	if err != nil {
		return 0, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return peerID, nil
}

func (c *codecClient) leaseFrame(frameHandle uint32, peerID uint64) (poolID, bufID, generation uint64, err error) {
	poolID, bufID, generation, err = c.proxy.LeaseFrame(stdcontext.Background(), frameHandle, peerID)
	if err != nil {
		return 0, 0, 0, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	return poolID, bufID, generation, nil
}
