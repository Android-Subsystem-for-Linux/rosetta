//go:build linux || android

package virtgpu

import (
	"errors"
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

const (
	kmsWireHeaderSize = 16

	// Client->Host RPC opcodes.
	kmsOpGetDisplayInfo = 1
	kmsOpAddFB          = 2
	kmsOpRmFB           = 3
	kmsOpAtomicCommit   = 4
	kmsOpWaitVBlank     = 5
	kmsOpDirtyFB        = 6

	// Host->Client async event opcodes (req_id == 0).
	kmsEventDisplayChanged = 101
	kmsEventFlipComplete   = 102
	kmsEventVBlank         = 103

	// Buffer kinds for kmsOpAddFB.
	kmsBufKindDumb       = 0
	kmsBufKindVirtgpuRes = 1
	kmsBufKindVideoFrame = 2

	// Commit flags for kmsOpAtomicCommit.
	kmsCommitFlagTestOnly      = 1 << 0
	kmsCommitFlagAllowModeset  = 1 << 1
	kmsCommitFlagWantFlipEvent = 1 << 2

	// Display flags packed in kmsDisplayInfo offset 24.
	kmsDisplayFlagAttached        = 1 << 0
	kmsDisplayFlagOutputMgrActive = 1 << 1

	kmsWirePlaneSize = 64
	kmsWireRectSize  = 16
	kmsWireCommitHdr = 24
	kmsWireMaxRecv   = 16384
)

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

type kmsResp struct {
	errno   uint32
	payload []byte
	fds     []int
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
	sendMu    sync.Mutex
	fdMu      sync.RWMutex
	fd        int
	closeOnce sync.Once
	closed    atomic.Bool
	nextReq   atomic.Uint32

	waitMu  sync.Mutex
	waiters map[uint32]chan kmsResp
	handler kmsEventHandler
	done    chan struct{}
}

func dialKmsClient(socketPath string, handler kmsEventHandler) (*kmsClient, error) {
	fd, err := hostdev.DialSeqpacket(socketPath)
	if err != nil {
		return nil, err
	}
	c := &kmsClient{
		fd:      fd,
		waiters: make(map[uint32]chan kmsResp),
		handler: handler,
		done:    make(chan struct{}),
	}
	go c.readLoop()
	return c, nil
}

func (c *kmsClient) close() {
	c.closeOnce.Do(func() {
		c.waitMu.Lock()
		c.closed.Store(true)
		c.waitMu.Unlock()
		c.fdMu.RLock()
		if c.fd >= 0 {
			_ = unix.Shutdown(c.fd, unix.SHUT_RDWR)
		}
		c.fdMu.RUnlock()
		<-c.done
	})
}

func (c *kmsClient) readLoop() {
	defer func() {
		c.failAllWaiters()
		if c.handler != nil {
			c.handler.onHostDisconnected(c)
		}
		c.fdMu.Lock()
		fd := c.fd
		c.fd = -1
		c.fdMu.Unlock()
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		close(c.done)
	}()

	buf := make([]byte, kmsWireMaxRecv)
	oob := make([]byte, unix.CmsgSpace(8*4))
	var fdScratch [8]int
	for {
		n, oobn, _, _, err := unix.Recvmsg(c.fd, buf, oob, unix.MSG_CMSG_CLOEXEC)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil || n < kmsWireHeaderSize {
			return
		}
		fds, parseErr := hostdev.ParseUnixRights(oob[:oobn], fdScratch[:0])
		if parseErr != nil {
			continue
		}
		op := u32At(buf, 0)
		reqID := u32At(buf, 4)
		flags := u32At(buf, 8)
		pLen := int(u32At(buf, 12))
		if kmsWireHeaderSize+pLen > n {
			hostdev.CloseFDs(fds)
			continue
		}
		payload := buf[kmsWireHeaderSize : kmsWireHeaderSize+pLen]
		if reqID == 0 {
			c.dispatchEvent(op, payload, fds)
			continue
		}
		var body []byte
		if pLen > 0 {
			body = make([]byte, pLen)
			copy(body, payload)
		}
		var outFDs []int
		if len(fds) > 0 {
			outFDs = append([]int(nil), fds...)
		}
		c.waitMu.Lock()
		ch := c.waiters[reqID]
		delete(c.waiters, reqID)
		c.waitMu.Unlock()
		if ch != nil {
			ch <- kmsResp{errno: flags, payload: body, fds: outFDs}
		} else {
			hostdev.CloseFDs(outFDs)
		}
	}
}

func (c *kmsClient) failAllWaiters() {
	c.waitMu.Lock()
	c.closed.Store(true)
	waiters := c.waiters
	c.waiters = make(map[uint32]chan kmsResp)
	c.waitMu.Unlock()
	for _, ch := range waiters {
		ch <- kmsResp{errno: uint32(unix.EPIPE)}
	}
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
		if len(payload) < 24 {
			hostdev.CloseFDs(fds)
			return
		}
		presentFD := -1
		if len(fds) > 0 {
			presentFD = fds[0]
			hostdev.CloseFDs(fds[1:])
		}
		c.handler.onFlipComplete(
			u64At(payload, 0),
			u64At(payload, 8),
			int64(u64At(payload, 16)),
			presentFD,
		)
	case kmsEventVBlank:
		hostdev.CloseFDs(fds)
		if len(payload) < 16 {
			return
		}
		c.handler.onVBlank(u64At(payload, 0), int64(u64At(payload, 8)))
	default:
		hostdev.CloseFDs(fds)
	}
}

func (c *kmsClient) call(op uint32, payload []byte, fds ...int) (kmsResp, error) {
	if c.closed.Load() {
		return kmsResp{}, linuxerr.EPIPE
	}
	reqID := c.nextReq.Add(1)
	if reqID == 0 {
		reqID = c.nextReq.Add(1)
	}
	ch := make(chan kmsResp, 1)
	c.waitMu.Lock()
	if c.closed.Load() {
		c.waitMu.Unlock()
		return kmsResp{}, linuxerr.EPIPE
	}
	c.waiters[reqID] = ch
	c.waitMu.Unlock()

	pkt := make([]byte, kmsWireHeaderSize+len(payload))
	put32(pkt, 0, op)
	put32(pkt, 4, reqID)
	put32(pkt, 8, 0)
	put32(pkt, 12, uint32(len(payload)))
	copy(pkt[kmsWireHeaderSize:], payload)

	c.sendMu.Lock()
	c.fdMu.RLock()
	var err error
	if c.fd < 0 || c.closed.Load() {
		err = linuxerr.EPIPE
	} else {
		err = hostdev.SendMsgRights(c.fd, pkt, unix.MSG_NOSIGNAL, fds...)
	}
	c.fdMu.RUnlock()
	c.sendMu.Unlock()
	if err != nil {
		c.waitMu.Lock()
		delete(c.waiters, reqID)
		c.waitMu.Unlock()
		return kmsResp{}, err
	}
	resp := <-ch
	if resp.errno != 0 {
		hostdev.CloseFDs(resp.fds)
		return kmsResp{}, unix.Errno(resp.errno)
	}
	return resp, nil
}

func decodeDisplayInfo(payload []byte) (kmsDisplayInfo, bool) {
	if len(payload) < 32 {
		return kmsDisplayInfo{}, false
	}
	numFmt := int(u32At(payload, 28))
	if numFmt > 64 || len(payload) < 32+numFmt*4 {
		return kmsDisplayInfo{}, false
	}
	fmts := make([]uint32, numFmt)
	for i := range numFmt {
		fmts[i] = u32At(payload, 32+i*4)
	}
	if len(fmts) == 0 {
		fmts = defaultPrimaryFormats()
	}
	flags := u32At(payload, 24)
	return kmsDisplayInfo{
		width:               u32At(payload, 0),
		height:              u32At(payload, 4),
		refreshMHz:          u32At(payload, 8),
		mmWidth:             u32At(payload, 12),
		mmHeight:            u32At(payload, 16),
		generation:          u32At(payload, 20),
		attached:            flags&kmsDisplayFlagAttached != 0,
		outputManagerActive: flags&kmsDisplayFlagOutputMgrActive != 0,
		formats:             fmts,
	}, true
}

func (c *kmsClient) getDisplayInfo() (kmsDisplayInfo, error) {
	resp, err := c.call(kmsOpGetDisplayInfo, nil)
	hostdev.CloseFDs(resp.fds)
	if err != nil {
		return kmsDisplayInfo{}, err
	}
	info, ok := decodeDisplayInfo(resp.payload)
	if !ok {
		return kmsDisplayInfo{}, linuxerr.EIO
	}
	return info, nil
}

func (c *kmsClient) addFB(fbID, bufKind, resHandle, width, height, fourccVal, pitch, offset uint32, modifier uint64, memFD int) error {
	var body [40]byte
	put32(body[:], 0, fbID)
	put32(body[:], 4, bufKind)
	put32(body[:], 8, resHandle)
	put32(body[:], 12, width)
	put32(body[:], 16, height)
	put32(body[:], 20, fourccVal)
	put32(body[:], 24, pitch)
	put32(body[:], 28, offset)
	put64(body[:], 32, modifier)
	var resp kmsResp
	var err error
	if memFD >= 0 {
		resp, err = c.call(kmsOpAddFB, body[:], memFD)
	} else {
		resp, err = c.call(kmsOpAddFB, body[:])
	}
	hostdev.CloseFDs(resp.fds)
	return err
}

func (c *kmsClient) rmFB(fbID uint32) error {
	var body [4]byte
	put32(body[:], 0, fbID)
	resp, err := c.call(kmsOpRmFB, body[:])
	hostdev.CloseFDs(resp.fds)
	return err
}

func (c *kmsClient) atomicCommit(commitID uint64, active bool, flags uint32, planes []kmsWirePlane, fenceFDs []int) error {
	totalRects := 0
	for _, p := range planes {
		totalRects += len(p.damage)
	}
	body := make([]byte, kmsWireCommitHdr+len(planes)*kmsWirePlaneSize+totalRects*kmsWireRectSize)
	put64(body, 0, commitID)
	if active {
		put32(body, 8, 1)
	}
	put32(body, 12, flags)
	put32(body, 16, uint32(len(planes)))
	put32(body, 20, uint32(totalRects))

	off := kmsWireCommitHdr
	for _, p := range planes {
		put32(body, off+0, p.planeIdx)
		put32(body, off+4, p.fbID)
		put32(body, off+8, p.srcX)
		put32(body, off+12, p.srcY)
		put32(body, off+16, p.srcW)
		put32(body, off+20, p.srcH)
		put32(body, off+24, uint32(p.crtcX))
		put32(body, off+28, uint32(p.crtcY))
		put32(body, off+32, p.crtcW)
		put32(body, off+36, p.crtcH)
		put32(body, off+40, uint32(p.hotspotX))
		put32(body, off+44, uint32(p.hotspotY))
		put32(body, off+48, p.alpha)
		put32(body, off+52, p.blendMode)
		put32(body, off+56, uint32(p.fenceIdx))
		put32(body, off+60, uint32(len(p.damage)))
		off += kmsWirePlaneSize
	}
	for _, p := range planes {
		for _, r := range p.damage {
			put32(body, off+0, uint32(r.x1))
			put32(body, off+4, uint32(r.y1))
			put32(body, off+8, uint32(r.x2))
			put32(body, off+12, uint32(r.y2))
			off += kmsWireRectSize
		}
	}
	resp, err := c.call(kmsOpAtomicCommit, body, fenceFDs...)
	hostdev.CloseFDs(resp.fds)
	return err
}

func (c *kmsClient) waitVBlank(targetSeq uint64) error {
	var body [8]byte
	put64(body[:], 0, targetSeq)
	resp, err := c.call(kmsOpWaitVBlank, body[:])
	hostdev.CloseFDs(resp.fds)
	return err
}

func (c *kmsClient) dirtyFB(fbID uint32, rects []kmsWireRect) error {
	body := make([]byte, 8+len(rects)*kmsWireRectSize)
	put32(body, 0, fbID)
	put32(body, 4, uint32(len(rects)))
	off := 8
	for _, r := range rects {
		put32(body, off+0, uint32(r.x1))
		put32(body, off+4, uint32(r.y1))
		put32(body, off+8, uint32(r.x2))
		put32(body, off+12, uint32(r.y2))
		off += kmsWireRectSize
	}
	resp, err := c.call(kmsOpDirtyFB, body)
	hostdev.CloseFDs(resp.fds)
	return err
}
