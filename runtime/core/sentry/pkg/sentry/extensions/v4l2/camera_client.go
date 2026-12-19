//go:build linux || android

package v4l2

import (
	"bytes"
	stdcontext "context"
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

// CameraSize describes one discrete camera capture resolution and its max FPS.
type CameraSize struct {
	Width  uint32
	Height uint32
	MaxFPS uint32
}

// CameraInfo caches static metadata returned by CameraTrade's CAM_CMD_LIST_CAMERAS
// so open/QUERYCAP/ENUM_FMT/S_FMT require zero host camera open.
type CameraInfo struct {
	CameraIndex        uint32
	Facing             uint32
	SensorOrientation  uint32
	MaxWidth           uint32
	MaxHeight          uint32
	MinWidth           uint32
	MinHeight          uint32
	SupportsHWZeroCopy bool
	Name               string
	Sizes              []CameraSize
}

type camFrameReadyEvent struct {
	slotIndex   uint32
	bytesUsed   uint32
	width       uint32
	height      uint32
	strideY     uint32
	strideUV    uint32
	uvOffset    uint32
	sequence    uint32
	timestampNs int64
	poolID      uint64
	bufID       uint64
	generation  uint64
	fenceFD     int
}

type camLeaseResp struct {
	poolID     uint64
	bufID      uint64
	generation uint64
	width      uint32
	height     uint32
}

type cameraEventSink interface {
	onFrameReady(ev camFrameReadyEvent)
	onCameraError(err error)
}

type cameraClient struct {
	conn *hostdev.SeqpacketClient
	sink cameraEventSink
}

func dialCameraClient(
	ctx stdcontext.Context,
	socketPath string,
	ensureHost EnsureHostFunc,
	broker *hostdev.AhbBroker,
	sink cameraEventSink,
) (*cameraClient, error) {
	c := &cameraClient{sink: sink}
	var onHealed func()
	if broker != nil {
		onHealed = func() { broker.InvalidateKey(cameraProducerKey(socketPath)) }
	}
	conn, err := dialWithSelfHeal(ctx, socketPath, ensureHost, onHealed, hostdev.SeqpacketConfig{
		MaxRecvSize: 8192,
		MaxRecvFDs:  4,
		OnMessage:   c.onMessage,
		OnDisconnect: func(unexpected bool) {
			if unexpected && c.sink != nil {
				c.sink.onCameraError(linuxerr.EPIPE)
			}
		},
	})
	if err != nil {
		return nil, err
	}
	c.conn = conn
	return c, nil
}

// ProbeCameras queries CameraTrade for all available Android cameras.
func ProbeCameras(ctx stdcontext.Context, socketPath string, ensureHost EnsureHostFunc) ([]CameraInfo, error) {
	client, err := dialCameraClient(ctx, socketPath, ensureHost, nil, nil)
	if err != nil {
		return nil, err
	}
	defer client.close()
	return client.listCameras()
}

func (c *cameraClient) close() { c.conn.Close() }

func (c *cameraClient) call(payload []byte, fds ...int) (hostdev.SeqpacketReply, error) {
	return c.conn.Call(payload, camOffSeq, fds...)
}

func (c *cameraClient) onMessage(sc *hostdev.SeqpacketClient, msg []byte, fds []int) {
	if len(msg) < camMsgHdrSize {
		hostdev.CloseFDs(fds)
		return
	}
	opcode := u32At(msg, camOffOpcode)
	switch opcode {
	case camRespOK, camRespCameras, camRespPeerID, camRespLease:
		sc.DeliverReply(u32At(msg, camOffSeq), msg, fds, nil)
	case camEvtFrameReady:
		c.dispatchFrameReady(msg, fds)
	case camEvtError:
		hostdev.CloseFDs(fds)
		if c.sink != nil && len(msg) >= camEvtErrorSize {
			err := errnoToError(int32(u32At(msg, camEvtErrOffErrno)))
			if err == nil {
				err = linuxerr.EIO
			}
			c.sink.onCameraError(err)
		}
	default:
		hostdev.CloseFDs(fds)
	}
}

func (c *cameraClient) dispatchFrameReady(msg []byte, fds []int) {
	if c.sink == nil || len(msg) < camEvtFrameReadySize {
		hostdev.CloseFDs(fds)
		return
	}
	fenceFD := -1
	if u32At(msg, camEvtFrameOffHasFence) != 0 && len(fds) >= 1 {
		fenceFD = fds[0]
		hostdev.CloseFDs(fds[1:])
	} else {
		hostdev.CloseFDs(fds)
	}
	c.sink.onFrameReady(camFrameReadyEvent{
		slotIndex:   u32At(msg, camEvtFrameOffSlotIndex),
		bytesUsed:   u32At(msg, camEvtFrameOffBytesUsed),
		width:       u32At(msg, camEvtFrameOffWidth),
		height:      u32At(msg, camEvtFrameOffHeight),
		strideY:     u32At(msg, camEvtFrameOffStrideY),
		strideUV:    u32At(msg, camEvtFrameOffStrideUV),
		uvOffset:    u32At(msg, camEvtFrameOffUVOffset),
		sequence:    u32At(msg, camEvtFrameOffSequence),
		timestampNs: i64At(msg, camEvtFrameOffTimestampNs),
		poolID:      u64At(msg, camEvtFrameOffPoolID),
		bufID:       u64At(msg, camEvtFrameOffBufID),
		generation:  u64At(msg, camEvtFrameOffGeneration),
		fenceFD:     fenceFD,
	})
}

func (c *cameraClient) listCameras() ([]CameraInfo, error) {
	var req [camMsgHdrSize]byte
	put32(req[:], camOffOpcode, camCmdListCameras)
	rep, err := c.call(req[:])
	if err != nil {
		return nil, err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < camRespListHdrSize || u32At(rep.Data, camOffOpcode) != camRespCameras {
		return nil, linuxerr.EIO
	}
	count := int(u32At(rep.Data, camRespListOffCount))
	if len(rep.Data) < camRespListHdrSize+count*camDeviceInfoSize {
		return nil, linuxerr.EIO
	}
	out := make([]CameraInfo, 0, count)
	for i := range count {
		off := camRespListHdrSize + i*camDeviceInfoSize
		rawName := rep.Data[off+camDevOffName : off+camDevOffName+camNameLen]
		if nul := bytes.IndexByte(rawName, 0); nul >= 0 {
			rawName = rawName[:nul]
		}
		name := string(rawName)
		camIdx := u32At(rep.Data, off+camDevOffCameraIndex)
		if name == "" {
			name = fmt.Sprintf("ASL Camera %d", camIdx)
		}
		numSizes := min(int(u32At(rep.Data, off+camDevOffNumSizes)), camMaxSizes)
		sizes := make([]CameraSize, 0, numSizes)
		for j := range numSizes {
			soff := off + camDevOffSizes + j*camSizeWireSize
			w := u32At(rep.Data, soff+camSizeOffWidth)
			h := u32At(rep.Data, soff+camSizeOffHeight)
			fps := u32At(rep.Data, soff+camSizeOffMaxFPS)
			if w > 0 && h > 0 {
				if fps == 0 {
					fps = 30
				}
				sizes = append(sizes, CameraSize{Width: w, Height: h, MaxFPS: fps})
			}
		}
		out = append(out, CameraInfo{
			CameraIndex:        camIdx,
			Facing:             u32At(rep.Data, off+camDevOffFacing),
			SensorOrientation:  u32At(rep.Data, off+camDevOffOrientation),
			MaxWidth:           u32At(rep.Data, off+camDevOffMaxWidth),
			MaxHeight:          u32At(rep.Data, off+camDevOffMaxHeight),
			MinWidth:           u32At(rep.Data, off+camDevOffMinWidth),
			MinHeight:          u32At(rep.Data, off+camDevOffMinHeight),
			SupportsHWZeroCopy: u32At(rep.Data, off+camDevOffFlags)&camCapFlagHWZeroCopy != 0,
			Name:               name,
			Sizes:              sizes,
		})
	}
	return out, nil
}

type camStartParams struct {
	cameraIndex uint32
	mode        uint32
	pixfmt      uint32
	width       uint32
	height      uint32
	fps         uint32
	numSlots    uint32
}

func (c *cameraClient) startStream(p camStartParams) error {
	var req [camStartStreamReqSize]byte
	put32(req[:], camOffOpcode, camCmdStartStream)
	put32(req[:], camStartOffCameraIndex, p.cameraIndex)
	put32(req[:], camStartOffMode, p.mode)
	put32(req[:], camStartOffPixfmt, p.pixfmt)
	put32(req[:], camStartOffWidth, p.width)
	put32(req[:], camStartOffHeight, p.height)
	put32(req[:], camStartOffFPS, p.fps)
	put32(req[:], camStartOffNumSlots, p.numSlots)
	return c.callOK(req[:])
}

func (c *cameraClient) registerSlot(slotIndex, size uint32, memfd int) error {
	var req [camRegisterSlotReqSize]byte
	put32(req[:], camOffOpcode, camCmdRegisterSlot)
	put32(req[:], camRegSlotOffIndex, slotIndex)
	put32(req[:], camRegSlotOffSize, size)
	return c.callOK(req[:], memfd)
}

func (c *cameraClient) queueSlot(slotIndex uint32) error {
	var req [camSlotReqSize]byte
	put32(req[:], camOffOpcode, camCmdQueueSlot)
	put32(req[:], camSlotOffIndex, slotIndex)
	return c.conn.Send(req[:])
}

func (c *cameraClient) attachAhbConsumer(ctrlFD, sideFD int) (uint64, error) {
	var req [camMsgHdrSize]byte
	put32(req[:], camOffOpcode, camCmdAttachAhbConsumer)
	rep, err := c.call(req[:], ctrlFD, sideFD)
	if err != nil {
		return 0, err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < camRespPeerIDSize || u32At(rep.Data, camOffOpcode) != camRespPeerID {
		return 0, linuxerr.EIO
	}
	if err := errnoToError(int32(u32At(rep.Data, camRespPeerIDOffStatus))); err != nil {
		return 0, err
	}
	return u64At(rep.Data, camRespPeerIDOffPeerID), nil
}

func (c *cameraClient) leaseSlot(slotIndex uint32, peerID uint64) (camLeaseResp, error) {
	var req [camLeaseSlotReqSize]byte
	put32(req[:], camOffOpcode, camCmdLeaseSlot)
	put32(req[:], camLeaseOffSlotIndex, slotIndex)
	put64(req[:], camLeaseOffPeerID, peerID)
	rep, err := c.call(req[:])
	if err != nil {
		return camLeaseResp{}, err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < camRespLeaseSize || u32At(rep.Data, camOffOpcode) != camRespLease {
		return camLeaseResp{}, linuxerr.EIO
	}
	if err := errnoToError(int32(u32At(rep.Data, camRespLeaseOffStatus))); err != nil {
		return camLeaseResp{}, err
	}
	return camLeaseResp{
		poolID:     u64At(rep.Data, camRespLeaseOffPoolID),
		bufID:      u64At(rep.Data, camRespLeaseOffBufID),
		generation: u64At(rep.Data, camRespLeaseOffGeneration),
		width:      u32At(rep.Data, camRespLeaseOffWidth),
		height:     u32At(rep.Data, camRespLeaseOffHeight),
	}, nil
}

func (c *cameraClient) stopStream() error {
	var req [camMsgHdrSize]byte
	put32(req[:], camOffOpcode, camCmdStopStream)
	return c.callOK(req[:])
}

func (c *cameraClient) callOK(req []byte, fds ...int) error {
	rep, err := c.call(req, fds...)
	if err != nil {
		return err
	}
	hostdev.CloseFDs(rep.FDs)
	if len(rep.Data) < camRespOKOffStatus+4 || u32At(rep.Data, camOffOpcode) != camRespOK {
		return linuxerr.EIO
	}
	return errnoToError(int32(u32At(rep.Data, camRespOKOffStatus)))
}
