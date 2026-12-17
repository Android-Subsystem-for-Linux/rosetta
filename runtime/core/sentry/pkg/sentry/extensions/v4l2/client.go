//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

type codecCap struct {
	codecID   uint32
	maxWidth  uint32
	maxHeight uint32
	flags     uint32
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

type videoEventSink interface {
	onInputDone(bufIndex uint32, status int32)
	onOutputReady(ev outputReadyEvent)
	onSourceChange(ev sourceChangeEvent)
	onEOS()
	onFatalError(err error)
}

// videoClient manages one bidirectional AF_UNIX SOCK_SEQPACKET connection to
// DisplayTrade's <socketDir>/video server.
type videoClient struct {
	conn *hostdev.SeqpacketClient
	sink videoEventSink
}

func dialVideoClient(socketPath string, sink videoEventSink) (*videoClient, error) {
	c := &videoClient{sink: sink}
	conn, err := hostdev.DialSeqpacketClient(socketPath, hostdev.SeqpacketConfig{
		MaxRecvSize: 4096,
		MaxRecvFDs:  4,
		OnMessage:   c.onMessage,
		OnDisconnect: func(unexpected bool) {
			if unexpected && c.sink != nil {
				c.sink.onFatalError(linuxerr.EPIPE)
			}
		},
	})
	if err != nil {
		return nil, err
	}
	c.conn = conn
	return c, nil
}

func (c *videoClient) close() { c.conn.Close() }

func (c *videoClient) sendRaw(payload []byte, fds ...int) error {
	return c.conn.Send(payload, fds...)
}

func (c *videoClient) call(payload []byte, fds ...int) (hostdev.SeqpacketReply, error) {
	return c.conn.Call(payload, videoOffSeq, fds...)
}

func (c *videoClient) onMessage(sc *hostdev.SeqpacketClient, msg []byte, fds []int) {
	if len(msg) < videoMsgHdrSize {
		hostdev.CloseFDs(fds)
		return
	}
	opcode := u32At(msg, videoOffOpcode)
	switch opcode {
	case videoRespOK, videoRespCaps:
		sc.DeliverReply(u32At(msg, videoOffSeq), msg, fds, nil)
	case videoEvtInputDone:
		hostdev.CloseFDs(fds)
		if c.sink != nil && len(msg) >= videoEvtInputDoneSize {
			c.sink.onInputDone(u32At(msg, videoEvtInDoneOffBufIndex), int32(u32At(msg, videoEvtInDoneOffStatus)))
		}
	case videoEvtOutputReady:
		c.dispatchOutputReady(msg, fds)
	case videoEvtSourceChange:
		hostdev.CloseFDs(fds)
		if c.sink != nil && len(msg) >= videoEvtSourceChangeSize {
			c.sink.onSourceChange(sourceChangeEvent{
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
	case videoEvtEOS:
		hostdev.CloseFDs(fds)
		if c.sink != nil {
			c.sink.onEOS()
		}
	case videoEvtError:
		hostdev.CloseFDs(fds)
		if c.sink != nil && len(msg) >= videoEvtErrorSize {
			err := errnoToError(int32(u32At(msg, videoEvtErrOffErrno)))
			if err == nil {
				err = linuxerr.EIO
			}
			c.sink.onFatalError(err)
		}
	default:
		hostdev.CloseFDs(fds)
	}
}

func (c *videoClient) dispatchOutputReady(msg []byte, fds []int) {
	if c.sink == nil || len(msg) < videoEvtOutputReadySize {
		hostdev.CloseFDs(fds)
		return
	}
	fenceFD := -1
	hasFence := u32At(msg, videoEvtOutOffHasFence) != 0
	if hasFence && len(fds) >= 1 {
		fenceFD = fds[0]
		hostdev.CloseFDs(fds[1:])
	} else {
		hostdev.CloseFDs(fds)
	}
	c.sink.onOutputReady(outputReadyEvent{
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
	})
}

func (c *videoClient) queryCaps() ([]codecCap, error) {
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

func (c *videoClient) createDecoder(codecID, width, height, poolSize, flags uint32) error {
	var req [videoCreateReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdCreate)
	put32(req[:], videoCreateOffCodecID, codecID)
	put32(req[:], videoCreateOffWidth, width)
	put32(req[:], videoCreateOffHeight, height)
	put32(req[:], videoCreateOffPoolSize, poolSize)
	put32(req[:], videoCreateOffFlags, flags)
	return c.callOK(req[:])
}

func (c *videoClient) queueInput(bufIndex, offset, length, flags uint32, ptsUs int64, memfd int) error {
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

func (c *videoClient) queueCapture(capIndex uint32, cpuMemfd int) error {
	var req [videoSlotReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdQueueCapture)
	put32(req[:], videoSlotOffIndex, capIndex)
	if cpuMemfd >= 0 {
		return c.sendRaw(req[:], cpuMemfd)
	}
	return c.sendRaw(req[:])
}

func (c *videoClient) releaseCapture(capIndex uint32) {
	var req [videoSlotReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdReleaseCapture)
	put32(req[:], videoSlotOffIndex, capIndex)
	_ = c.sendRaw(req[:])
}

func (c *videoClient) flush() error {
	var req [videoMsgHdrSize]byte
	put32(req[:], videoOffOpcode, videoCmdFlush)
	return c.callOK(req[:])
}

func (c *videoClient) drain() error {
	var req [videoMsgHdrSize]byte
	put32(req[:], videoOffOpcode, videoCmdDrain)
	return c.callOK(req[:])
}

func (c *videoClient) readFrame(frameHandle uint32, dstFD int) error {
	var req [videoSlotReqSize]byte
	put32(req[:], videoOffOpcode, videoCmdReadFrame)
	put32(req[:], videoSlotOffIndex, frameHandle)
	return c.callOK(req[:], dstFD)
}

func (c *videoClient) destroy() error {
	var req [videoMsgHdrSize]byte
	put32(req[:], videoOffOpcode, videoCmdDestroy)
	return c.callOK(req[:])
}

func (c *videoClient) callOK(req []byte, fds ...int) error {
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
