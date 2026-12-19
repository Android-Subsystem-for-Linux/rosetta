//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"errors"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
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

func dialWithSelfHeal(
	ctx stdcontext.Context,
	socketPath string,
	ensureHost EnsureHostFunc,
	onHealed func(),
	cfg hostdev.SeqpacketConfig,
) (*hostdev.SeqpacketClient, error) {
	conn, err := hostdev.DialSeqpacketClient(socketPath, cfg)
	if err == nil {
		return conn, nil
	}
	if ensureHost == nil || (!errors.Is(err, unix.ENOENT) && !errors.Is(err, unix.ECONNREFUSED)) {
		return nil, err
	}
	if healErr := ensureHost(ctx); healErr != nil {
		return nil, healErr
	}
	if onHealed != nil {
		onHealed()
	}
	return hostdev.DialSeqpacketClient(socketPath, cfg)
}

// codecClient manages one bidirectional AF_UNIX SOCK_SEQPACKET connection to
// CodecTrade's <dataDir>/run/codec/video server (used by both /dev/video32 and /dev/video33).
type codecClient struct {
	conn    *hostdev.SeqpacketClient
	decSink videoEventSink
	encSink encEventSink
}

func dialCodecClient(
	ctx stdcontext.Context,
	socketPath string,
	ensureHost EnsureHostFunc,
	broker *hostdev.AhbBroker,
	decSink videoEventSink,
	encSink encEventSink,
) (*codecClient, error) {
	c := &codecClient{decSink: decSink, encSink: encSink}
	var onHealed func()
	if broker != nil {
		onHealed = func() { broker.InvalidateKey(codecProducerKey(socketPath)) }
	}
	conn, err := dialWithSelfHeal(ctx, socketPath, ensureHost, onHealed, hostdev.SeqpacketConfig{
		MaxRecvSize: 4096,
		MaxRecvFDs:  4,
		OnMessage:   c.onMessage,
		OnDisconnect: func(unexpected bool) {
			if !unexpected {
				return
			}
			if c.decSink != nil {
				c.decSink.onFatalError(linuxerr.EPIPE)
			}
			if c.encSink != nil {
				c.encSink.onFatalError(linuxerr.EPIPE)
			}
		},
	})
	if err != nil {
		return nil, err
	}
	c.conn = conn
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

func (c *codecClient) close()                                   { c.conn.Close() }
func (c *codecClient) sendRaw(payload []byte, fds ...int) error { return c.conn.Send(payload, fds...) }
func (c *codecClient) call(payload []byte, fds ...int) (hostdev.SeqpacketReply, error) {
	return c.conn.Call(payload, videoOffSeq, fds...)
}

func (c *codecClient) onMessage(sc *hostdev.SeqpacketClient, msg []byte, fds []int) {
	if len(msg) < videoMsgHdrSize {
		hostdev.CloseFDs(fds)
		return
	}
	opcode := u32At(msg, videoOffOpcode)
	switch opcode {
	case videoRespOK, videoRespCaps, videoRespPeerID, videoRespLeaseFrame, videoRespEncCaps:
		sc.DeliverReply(u32At(msg, videoOffSeq), msg, fds, nil)
	case videoEvtInputDone:
		hostdev.CloseFDs(fds)
		if c.decSink != nil && len(msg) >= videoEvtInputDoneSize {
			c.decSink.onInputDone(u32At(msg, videoEvtInDoneOffBufIndex), int32(u32At(msg, videoEvtInDoneOffStatus)))
		}
	case videoEvtOutputReady:
		c.dispatchOutputReady(msg, fds)
	case videoEvtSourceChange:
		hostdev.CloseFDs(fds)
		if c.decSink != nil && len(msg) >= videoEvtSourceChangeSize {
			c.decSink.onSourceChange(sourceChangeEvent{
				width:          u32At(msg, videoEvtSrcOffWidth),
				height:         u32At(msg, videoEvtSrcOffHeight),
				cropLeft:       u32At(msg, videoEvtSrcOffCropLeft),
				cropTop:        u32At(msg, videoEvtSrcOffCropTop),
				cropWidth:      u32At(msg, videoEvtSrcOffCropWidth),
				cropHeight:     u32At(msg, videoEvtSrcOffCropHeight),
				fourcc:         u32At(msg, videoEvtSrcOffFourcc),
				colorStd:       u32At(msg, videoEvtSrcOffColorStd),
				colorXfer:      u32At(msg, videoEvtSrcOffColorXfer),
				colorRange:     u32At(msg, videoEvtSrcOffColorRange),
				minCaptureBufs: u32At(msg, videoEvtSrcOffMinCaptureBufs),
			})
		}
	case videoEncEvtInputDone:
		c.dispatchEncInputDone(msg, fds)
	case videoEncEvtOutputReady:
		hostdev.CloseFDs(fds)
		if c.encSink != nil && len(msg) >= videoEncEvtOutputReadySize {
			c.encSink.onEncOutputReady(encOutputReadyEvent{
				capIndex:  u32At(msg, videoEncEvtOutOffCapIndex),
				bytesUsed: u32At(msg, videoEncEvtOutOffBytesUsed),
				flags:     u32At(msg, videoEncEvtOutOffFlags),
				ptsUs:     i64At(msg, videoEncEvtOutOffPtsUs),
			})
		}
	case videoEvtEOS:
		hostdev.CloseFDs(fds)
		if c.decSink != nil {
			c.decSink.onEOS()
		}
		if c.encSink != nil {
			c.encSink.onEOS()
		}
	case videoEvtError:
		hostdev.CloseFDs(fds)
		if len(msg) >= videoEvtErrorSize {
			err := errnoToError(int32(u32At(msg, videoEvtErrOffErrno)))
			if err == nil {
				err = linuxerr.EIO
			}
			if c.decSink != nil {
				c.decSink.onFatalError(err)
			}
			if c.encSink != nil {
				c.encSink.onFatalError(err)
			}
		}
	default:
		hostdev.CloseFDs(fds)
	}
}

func (c *codecClient) dispatchOutputReady(msg []byte, fds []int) {
	if c.decSink == nil || len(msg) < videoEvtOutputReadySize {
		hostdev.CloseFDs(fds)
		return
	}
	fenceFD := -1
	if u32At(msg, videoEvtOutOffHasFence) != 0 && len(fds) >= 1 {
		fenceFD = fds[0]
		hostdev.CloseFDs(fds[1:])
	} else {
		hostdev.CloseFDs(fds)
	}
	c.decSink.onOutputReady(outputReadyEvent{
		capIndex:    u32At(msg, videoEvtOutOffCapIndex),
		frameHandle: u32At(msg, videoEvtOutOffFrameHandle),
		width:       u32At(msg, videoEvtOutOffWidth),
		height:      u32At(msg, videoEvtOutOffHeight),
		strideY:     u32At(msg, videoEvtOutOffStrideY),
		strideUV:    u32At(msg, videoEvtOutOffStrideUV),
		uvOffset:    u32At(msg, videoEvtOutOffUVOffset),
		fourcc:      u32At(msg, videoEvtOutOffFourcc),
		ptsUs:       i64At(msg, videoEvtOutOffPtsUs),
		flags:       u32At(msg, videoEvtOutOffFlags),
		cropLeft:    u32At(msg, videoEvtOutOffCropLeft),
		cropTop:     u32At(msg, videoEvtOutOffCropTop),
		cropWidth:   u32At(msg, videoEvtOutOffCropWidth),
		cropHeight:  u32At(msg, videoEvtOutOffCropHeight),
		colorStd:    u32At(msg, videoEvtOutOffColorStd),
		colorXfer:   u32At(msg, videoEvtOutOffColorXfer),
		colorRange:  u32At(msg, videoEvtOutOffColorRange),
		fenceFD:     fenceFD,
		poolID:      u64At(msg, videoEvtOutOffPoolID),
		bufID:       u64At(msg, videoEvtOutOffBufID),
		generation:  u64At(msg, videoEvtOutOffGeneration),
	})
}

func (c *codecClient) dispatchEncInputDone(msg []byte, fds []int) {
	if c.encSink == nil || len(msg) < videoEncEvtInputDoneSize {
		hostdev.CloseFDs(fds)
		return
	}
	fenceFD := -1
	if u32At(msg, videoEncEvtInDoneOffHasFence) != 0 && len(fds) >= 1 {
		fenceFD = fds[0]
		hostdev.CloseFDs(fds[1:])
	} else {
		hostdev.CloseFDs(fds)
	}
	c.encSink.onEncInputDone(
		u32At(msg, videoEncEvtInDoneOffBufIndex),
		int32(u32At(msg, videoEncEvtInDoneOffStatus)),
		fenceFD,
	)
}

func (c *codecClient) queryCaps() ([]codecCap, error) {
	var req [videoMsgHdrSize]byte
	put32(req[:], videoOffOpcode, videoCmdQueryCaps)
	rep, err := c.call(req[:])
	if err != nil {
		return nil, err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < videoRespCapsHdrSize || u32At(rep.Data, videoOffOpcode) != videoRespCaps {
		return nil, linuxerr.EIO
	}
	count := int(u32At(rep.Data, videoRespCapsOffCount))
	if len(rep.Data) < videoRespCapsHdrSize+count*videoCodecCapSize {
		return nil, linuxerr.EIO
	}
	caps := make([]codecCap, 0, count)
	for i := range count {
		off := videoRespCapsHdrSize + i*videoCodecCapSize
		caps = append(caps, codecCap{
			codecID:   u32At(rep.Data, off+videoCapOffCodecID),
			maxWidth:  u32At(rep.Data, off+videoCapOffMaxWidth),
			maxHeight: u32At(rep.Data, off+videoCapOffMaxHeight),
			flags:     u32At(rep.Data, off+videoCapOffFlags),
		})
	}
	return caps, nil
}

func (c *codecClient) createDecoder(codecID, width, height, poolSize, flags uint32) error {
	var req [videoCreateReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdCreate)
	put32(req[:], videoCreateOffCodecID, codecID)
	put32(req[:], videoCreateOffWidth, width)
	put32(req[:], videoCreateOffHeight, height)
	put32(req[:], videoCreateOffPoolSize, poolSize)
	put32(req[:], videoCreateOffFlags, flags)
	return c.callOK(req[:])
}

func (c *codecClient) queueInput(bufIndex, offset, length, flags uint32, ptsUs int64, memfd int) error {
	var req [videoQueueInputReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdQueueInput)
	put32(req[:], videoQueueInOffBufIndex, bufIndex)
	put32(req[:], videoQueueInOffOffset, offset)
	put32(req[:], videoQueueInOffLength, length)
	put32(req[:], videoQueueInOffFlags, flags)
	putI64(req[:], videoQueueInOffPtsUs, ptsUs)
	if memfd >= 0 {
		return c.sendRaw(req[:], memfd)
	}
	return c.sendRaw(req[:])
}

func (c *codecClient) queueCapture(capIndex uint32, cpuMemfd int) error {
	var req [videoSlotReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdQueueCapture)
	put32(req[:], videoSlotOffIndex, capIndex)
	if cpuMemfd >= 0 {
		return c.sendRaw(req[:], cpuMemfd)
	}
	return c.sendRaw(req[:])
}

func (c *codecClient) releaseCapture(capIndex uint32) {
	var req [videoSlotReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdReleaseCapture)
	put32(req[:], videoSlotOffIndex, capIndex)
	_ = c.sendRaw(req[:])
}

func (c *codecClient) flush() error   { return c.callSimpleOK(videoCmdFlush) }
func (c *codecClient) drain() error   { return c.callSimpleOK(videoCmdDrain) }
func (c *codecClient) destroy() error { return c.callSimpleOK(videoCmdDestroy) }

func (c *codecClient) readFrame(frameHandle uint32, dstFD int) error {
	var req [videoSlotReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdReadFrame)
	put32(req[:], videoSlotOffIndex, frameHandle)
	return c.callOK(req[:], dstFD)
}

func (c *codecClient) attachAhbConsumer(ctrlFD, sideFD int) (uint64, error) {
	return c.callPeerID(videoCmdAttachAhbConsumer, ctrlFD, sideFD)
}

func (c *codecClient) attachAhbProducer(ctrlFD, sideFD int) (uint64, error) {
	return c.callPeerID(videoCmdAttachAhbProducer, ctrlFD, sideFD)
}

func (c *codecClient) callPeerID(opcode uint32, ctrlFD, sideFD int) (uint64, error) {
	var req [videoMsgHdrSize]byte
	put32(req[:], videoOffOpcode, opcode)
	rep, err := c.call(req[:], ctrlFD, sideFD)
	if err != nil {
		return 0, err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < videoRespPeerIDSize || u32At(rep.Data, videoOffOpcode) != videoRespPeerID {
		return 0, linuxerr.EIO
	}
	if err := errnoToError(int32(u32At(rep.Data, videoRespPeerIDOffStatus))); err != nil {
		return 0, err
	}
	return u64At(rep.Data, videoRespPeerIDOffPeerID), nil
}

func (c *codecClient) leaseFrame(frameHandle uint32, peerID uint64) (poolID, bufID, generation uint64, err error) {
	var req [videoLeaseFrameReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdLeaseFrame)
	put32(req[:], videoLeaseOffFrameHandle, frameHandle)
	put64(req[:], videoLeaseOffPeerID, peerID)
	rep, err := c.call(req[:])
	if err != nil {
		return 0, 0, 0, err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < videoRespLeaseFrameSize || u32At(rep.Data, videoOffOpcode) != videoRespLeaseFrame {
		return 0, 0, 0, linuxerr.EIO
	}
	if err := errnoToError(int32(u32At(rep.Data, videoRespLeaseOffStatus))); err != nil {
		return 0, 0, 0, err
	}
	return u64At(rep.Data, videoRespLeaseOffPoolID),
		u64At(rep.Data, videoRespLeaseOffBufID),
		u64At(rep.Data, videoRespLeaseOffGeneration),
		nil
}

func (c *codecClient) callSimpleOK(opcode uint32) error {
	var req [videoMsgHdrSize]byte
	put32(req[:], videoOffOpcode, opcode)
	return c.callOK(req[:])
}

func (c *codecClient) callOK(req []byte, fds ...int) error {
	rep, err := c.call(req, fds...)
	if err != nil {
		return err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < videoRespOKOffStatus+4 || u32At(rep.Data, videoOffOpcode) != videoRespOK {
		return linuxerr.EIO
	}
	return errnoToError(int32(u32At(rep.Data, videoRespOKOffStatus)))
}
