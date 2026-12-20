//go:build linux || android

package virtgpu

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

// Wire opcodes, flags, limits, sizes, and field offsets are generated into
// `kms_abi_generated.go` from `contracts/abi/rust/kms/src/lib.rs` by //tools/abi-codegen.

// kmsDisplayInfo is the host display geometry and supported format list.
type kmsDisplayInfo struct {
	width               uint32
	height              uint32
	refreshMHz          uint32
	mmWidth             uint32
	mmHeight            uint32
	generation          uint32
	attached            bool
	outputManagerActive bool
	formats             []uint32
}

type kmsWireRect struct {
	x1, y1, x2, y2 int32
}

type kmsWirePlane struct {
	planeIdx  uint32
	fbID      uint32
	srcX      uint32
	srcY      uint32
	srcW      uint32
	srcH      uint32
	crtcX     int32
	crtcY     int32
	crtcW     uint32
	crtcH     uint32
	hotspotX  int32
	hotspotY  int32
	alpha     uint32
	blendMode uint32
	fenceIdx  int32
	damage    []kmsWireRect
}

type kmsEventHandler interface {
	onDisplayChanged(info kmsDisplayInfo)
	onFlipComplete(commitID, seq uint64, tsNs int64, presentFenceFD int)
	onVBlank(seq uint64, tsNs int64)
	onHostDisconnected(c *kmsClient)
}

// kmsClient maintains a persistent SOCK_SEQPACKET connection to DisplayTrade's
// `<dir>/kms` server, multiplexing synchronous RPCs and async display/flip/vblank
// events on a background reader goroutine.
type kmsClient struct {
	conn    *hostdev.SeqpacketClient
	handler kmsEventHandler
}

func dialKmsClient(socketPath string, handler kmsEventHandler) (*kmsClient, error) {
	c := &kmsClient{handler: handler}
	conn, err := hostdev.DialSeqpacketClient(socketPath, hostdev.SeqpacketConfig{
		MaxRecvSize: kmsWireMaxRecv,
		MaxRecvFDs:  8,
		OnMessage:   c.onMessage,
		OnDisconnect: func(bool) {
			if c.handler != nil {
				c.handler.onHostDisconnected(c)
			}
		},
	})
	if err != nil {
		return nil, err
	}
	c.conn = conn
	return c, nil
}

func (c *kmsClient) close()         { c.conn.Close() }
func (c *kmsClient) isClosed() bool { return c.conn.Closed() }

func (c *kmsClient) onMessage(sc *hostdev.SeqpacketClient, pkt []byte, fds []int) {
	if len(pkt) < kmsWireHeaderSize {
		hostdev.CloseFDs(fds)
		return
	}
	op := u32At(pkt, kmsHdrOffOp)
	reqID := u32At(pkt, kmsHdrOffReqID)
	flags := u32At(pkt, kmsHdrOffFlags)
	pLen := int(u32At(pkt, kmsHdrOffPayloadLen))
	if kmsWireHeaderSize+pLen > len(pkt) {
		hostdev.CloseFDs(fds)
		return
	}
	payload := pkt[kmsWireHeaderSize : kmsWireHeaderSize+pLen]
	if reqID == 0 {
		c.dispatchEvent(op, payload, fds)
		return
	}
	var err error
	if flags != 0 {
		err = unix.Errno(flags)
	}
	sc.DeliverReply(reqID, payload, fds, err)
}

func (c *kmsClient) dispatchEvent(op uint32, payload []byte, fds []int) {
	if c.handler == nil {
		hostdev.CloseFDs(fds)
		return
	}
	switch op {
	case kmsEventDisplayChanged:
		hostdev.CloseFDs(fds)
		if info, ok := decodeDisplayInfo(payload); ok {
			c.handler.onDisplayChanged(info)
		}
	case kmsEventFlipComplete:
		if len(payload) < kmsWireFlipEventSize {
			hostdev.CloseFDs(fds)
			return
		}
		presentFD := -1
		if len(fds) > 0 {
			presentFD = fds[0]
			hostdev.CloseFDs(fds[1:])
		}
		c.handler.onFlipComplete(
			u64At(payload, kmsFlipOffCommitID),
			u64At(payload, kmsFlipOffSeq),
			int64(u64At(payload, kmsFlipOffTsNs)),
			presentFD,
		)
	case kmsEventVBlank:
		hostdev.CloseFDs(fds)
		if len(payload) < kmsWireVBlankEventSize {
			return
		}
		c.handler.onVBlank(u64At(payload, kmsVBlankOffSeq), int64(u64At(payload, kmsVBlankOffTsNs)))
	default:
		hostdev.CloseFDs(fds)
	}
}

func (c *kmsClient) call(op uint32, payload []byte, fds ...int) (hostdev.SeqpacketReply, error) {
	pkt := make([]byte, kmsWireHeaderSize+len(payload))
	put32(pkt, kmsHdrOffOp, op)
	put32(pkt, kmsHdrOffPayloadLen, uint32(len(payload)))
	copy(pkt[kmsWireHeaderSize:], payload)
	return c.conn.Call(pkt, kmsHdrOffReqID, fds...)
}

func (c *kmsClient) callDiscard(op uint32, payload []byte, fds ...int) error {
	resp, err := c.call(op, payload, fds...)
	hostdev.CloseFDs(resp.FDs)
	return err
}

func decodeDisplayInfo(payload []byte) (kmsDisplayInfo, bool) {
	if len(payload) < kmsWireDisplayInfoHdr {
		return kmsDisplayInfo{}, false
	}
	numFmt := int(u32At(payload, kmsDisplayOffNumFormats))
	if numFmt > kmsWireMaxFormats || len(payload) < kmsWireDisplayInfoHdr+numFmt*4 {
		return kmsDisplayInfo{}, false
	}
	fmts := make([]uint32, numFmt)
	for i := range numFmt {
		fmts[i] = u32At(payload, kmsWireDisplayInfoHdr+i*4)
	}
	if len(fmts) == 0 {
		fmts = defaultPrimaryFormats()
	}
	flags := u32At(payload, kmsDisplayOffFlags)
	return kmsDisplayInfo{
		width:               u32At(payload, kmsDisplayOffWidth),
		height:              u32At(payload, kmsDisplayOffHeight),
		refreshMHz:          u32At(payload, kmsDisplayOffRefreshMHz),
		mmWidth:             u32At(payload, kmsDisplayOffMMWidth),
		mmHeight:            u32At(payload, kmsDisplayOffMMHeight),
		generation:          u32At(payload, kmsDisplayOffGeneration),
		attached:            flags&kmsDisplayFlagAttached != 0,
		outputManagerActive: flags&kmsDisplayFlagOutputMgrActive != 0,
		formats:             fmts,
	}, true
}

func (c *kmsClient) getDisplayInfo() (kmsDisplayInfo, error) {
	resp, err := c.call(kmsOpGetDisplayInfo, nil)
	hostdev.CloseFDs(resp.FDs)
	if err != nil {
		return kmsDisplayInfo{}, err
	}
	info, ok := decodeDisplayInfo(resp.Data)
	if !ok {
		return kmsDisplayInfo{}, linuxerr.EIO
	}
	return info, nil
}

func (c *kmsClient) addFB(fbID, bufKind, resHandle, width, height, fourccVal, pitch, offset uint32, modifier uint64, memFD int) error {
	var body [kmsWireAddFBSize]byte
	put32(body[:], kmsAddFBOffFBID, fbID)
	put32(body[:], kmsAddFBOffBufKind, bufKind)
	put32(body[:], kmsAddFBOffResHandle, resHandle)
	put32(body[:], kmsAddFBOffWidth, width)
	put32(body[:], kmsAddFBOffHeight, height)
	put32(body[:], kmsAddFBOffFourcc, fourccVal)
	put32(body[:], kmsAddFBOffPitch, pitch)
	put32(body[:], kmsAddFBOffOffset, offset)
	put64(body[:], kmsAddFBOffModifier, modifier)
	if memFD >= 0 {
		return c.callDiscard(kmsOpAddFB, body[:], memFD)
	}
	return c.callDiscard(kmsOpAddFB, body[:])
}

func (c *kmsClient) rmFB(fbID uint32) error {
	var body [4]byte
	put32(body[:], 0, fbID)
	return c.callDiscard(kmsOpRmFB, body[:])
}

func (c *kmsClient) atomicCommit(commitID uint64, active bool, flags uint32, planes []kmsWirePlane, fenceFDs []int) error {
	totalRects := 0
	for _, p := range planes {
		totalRects += len(p.damage)
	}
	body := make([]byte, kmsWireCommitHdr+len(planes)*kmsWirePlaneSize+totalRects*kmsWireRectSize)
	put64(body, kmsCommitOffCommitID, commitID)
	if active {
		put32(body, kmsCommitOffActive, 1)
	}
	put32(body, kmsCommitOffFlags, flags)
	put32(body, kmsCommitOffNumPlanes, uint32(len(planes)))
	put32(body, kmsCommitOffTotalRects, uint32(totalRects))

	off := kmsWireCommitHdr
	for _, p := range planes {
		put32(body, off+kmsPlaneOffIdx, p.planeIdx)
		put32(body, off+kmsPlaneOffFBID, p.fbID)
		put32(body, off+kmsPlaneOffSrcX, p.srcX)
		put32(body, off+kmsPlaneOffSrcY, p.srcY)
		put32(body, off+kmsPlaneOffSrcW, p.srcW)
		put32(body, off+kmsPlaneOffSrcH, p.srcH)
		put32(body, off+kmsPlaneOffCrtcX, uint32(p.crtcX))
		put32(body, off+kmsPlaneOffCrtcY, uint32(p.crtcY))
		put32(body, off+kmsPlaneOffCrtcW, p.crtcW)
		put32(body, off+kmsPlaneOffCrtcH, p.crtcH)
		put32(body, off+kmsPlaneOffHotspotX, uint32(p.hotspotX))
		put32(body, off+kmsPlaneOffHotspotY, uint32(p.hotspotY))
		put32(body, off+kmsPlaneOffAlpha, p.alpha)
		put32(body, off+kmsPlaneOffBlendMode, p.blendMode)
		put32(body, off+kmsPlaneOffFenceIdx, uint32(p.fenceIdx))
		put32(body, off+kmsPlaneOffDamageCount, uint32(len(p.damage)))
		off += kmsWirePlaneSize
	}
	for _, p := range planes {
		for _, r := range p.damage {
			put32(body, off+kmsRectOffX1, uint32(r.x1))
			put32(body, off+kmsRectOffY1, uint32(r.y1))
			put32(body, off+kmsRectOffX2, uint32(r.x2))
			put32(body, off+kmsRectOffY2, uint32(r.y2))
			off += kmsWireRectSize
		}
	}
	return c.callDiscard(kmsOpAtomicCommit, body, fenceFDs...)
}

func (c *kmsClient) waitVBlank(targetSeq uint64) error {
	var body [8]byte
	put64(body[:], 0, targetSeq)
	return c.callDiscard(kmsOpWaitVBlank, body[:])
}

func (c *kmsClient) dirtyFB(fbID uint32, rects []kmsWireRect) error {
	body := make([]byte, kmsWireDirtyFBHdr+len(rects)*kmsWireRectSize)
	put32(body, 0, fbID)
	put32(body, 4, uint32(len(rects)))
	off := kmsWireDirtyFBHdr
	for _, r := range rects {
		put32(body, off+kmsRectOffX1, uint32(r.x1))
		put32(body, off+kmsRectOffY1, uint32(r.y1))
		put32(body, off+kmsRectOffX2, uint32(r.x2))
		put32(body, off+kmsRectOffY2, uint32(r.y2))
		off += kmsWireRectSize
	}
	return c.callDiscard(kmsOpDirtyFB, body)
}

func (c *kmsClient) attachAhbProducer(ctrlFD, sideFD int) (uint64, error) {
	resp, err := c.call(kmsOpAttachAhbProducer, nil, ctrlFD, sideFD)
	hostdev.CloseFDs(resp.FDs)
	if err != nil {
		return 0, err
	}
	if len(resp.Data) < kmsWireAttachProducerRespSize {
		return 0, linuxerr.EIO
	}
	return u64At(resp.Data, kmsAttachProdRespOffPeerChannelID), nil
}

func (c *kmsClient) importExternalAhb(
	peerChannelID, poolID, bufID, generation uint64,
	width, height, fourcc, existingHandle uint32,
	acquireFenceFD int,
) (uint32, error) {
	var body [kmsWireImportAhbReqSize]byte
	put64(body[:], kmsImportAhbOffPeerChannelID, peerChannelID)
	put64(body[:], kmsImportAhbOffPoolID, poolID)
	put64(body[:], kmsImportAhbOffBufID, bufID)
	put64(body[:], kmsImportAhbOffGeneration, generation)
	put32(body[:], kmsImportAhbOffWidth, width)
	put32(body[:], kmsImportAhbOffHeight, height)
	put32(body[:], kmsImportAhbOffFourcc, fourcc)
	put32(body[:], kmsImportAhbOffExistingHandle, existingHandle)

	var (
		resp hostdev.SeqpacketReply
		err  error
	)
	if acquireFenceFD >= 0 {
		resp, err = c.call(kmsOpImportExternalAhb, body[:], acquireFenceFD)
	} else {
		resp, err = c.call(kmsOpImportExternalAhb, body[:])
	}
	hostdev.CloseFDs(resp.FDs)
	if err != nil {
		return 0, err
	}
	if len(resp.Data) < kmsWireImportAhbRespSize {
		return 0, linuxerr.EIO
	}
	cbHandle := u32At(resp.Data, kmsImportAhbRespOffCbHandle)
	if cbHandle == 0 {
		return 0, linuxerr.EIO
	}
	return cbHandle, nil
}

func (c *kmsClient) releaseExternalAhb(resHandle uint32) error {
	var body [kmsWireReleaseAhbReqSize]byte
	put32(body[:], kmsReleaseAhbOffCbHandle, resHandle)
	return c.callDiscard(kmsOpReleaseExternalAhb, body[:])
}

func (c *kmsClient) attachAhbConsumer(ctrlFD, sideFD int) (uint64, error) {
	resp, err := c.call(kmsOpAttachAhbConsumer, nil, ctrlFD, sideFD)
	hostdev.CloseFDs(resp.FDs)
	if err != nil {
		return 0, err
	}
	if len(resp.Data) < kmsWireAttachConsumerRespSize {
		return 0, linuxerr.EIO
	}
	return u64At(resp.Data, kmsAttachConsRespOffPeerID), nil
}

func (c *kmsClient) exportColorBufferAhb(cbHandle uint32, peerID uint64, acquireFenceFD int) (hostdev.AhbLease, error) {
	var body [kmsWireExportCbReqSize]byte
	put64(body[:], kmsExportCbReqOffPeerID, peerID)
	put32(body[:], kmsExportCbReqOffCbHandle, cbHandle)
	var (
		resp hostdev.SeqpacketReply
		err  error
	)
	if acquireFenceFD >= 0 {
		put32(body[:], kmsExportCbReqOffHasFence, 1)
		resp, err = c.call(kmsOpExportColorBufferAhb, body[:], acquireFenceFD)
	} else {
		resp, err = c.call(kmsOpExportColorBufferAhb, body[:])
	}
	hostdev.CloseFDs(resp.FDs)
	if err != nil {
		return hostdev.AhbLease{}, err
	}
	if len(resp.Data) < kmsWireExportCbRespSize {
		return hostdev.AhbLease{}, linuxerr.EIO
	}
	return hostdev.AhbLease{
		PoolID:     u64At(resp.Data, kmsExportCbRespOffPoolID),
		BufID:      u64At(resp.Data, kmsExportCbRespOffBufID),
		Generation: u64At(resp.Data, kmsExportCbRespOffGeneration),
		Width:      u32At(resp.Data, kmsExportCbRespOffWidth),
		Height:     u32At(resp.Data, kmsExportCbRespOffHeight),
		FourCC:     u32At(resp.Data, kmsExportCbRespOffFourcc),
	}, nil
}
