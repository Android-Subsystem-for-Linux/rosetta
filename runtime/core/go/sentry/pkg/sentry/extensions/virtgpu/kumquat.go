//go:build linux || android

package virtgpu

import (
	"errors"
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

// kumquatConn is a serialized host AF_UNIX SOCK_SEQPACKET client speaking the
// magma-gpu Kumquat wire protocol to DisplayTrade's host GPU server.
// Callers serialize all methods under drmFD.mu (or exclusive ownership during
// initialization/teardown), so the connection reuses fixed recv/submit buffers.
type kumquatConn struct {
	fd         int
	capsetMask uint64
	capsets    map[uint32][]byte
	recvBuf    [kumquatMaxCommandSize]byte
	oobBuf     []byte
	submitBuf  [kumquatMaxCommandSize]byte
	fdsBuf     [4]int
}

func dialKumquat(socketPath string) (*kumquatConn, error) {
	fd, err := hostdev.DialSeqpacket(socketPath)
	if err != nil {
		return nil, err
	}
	c := &kumquatConn{
		fd:      fd,
		capsets: make(map[uint32][]byte),
		oobBuf:  make([]byte, unix.CmsgSpace(4*4)),
	}
	if err := c.queryCapsets(); err != nil {
		_ = c.close()
		return nil, err
	}
	return c, nil
}

func (c *kumquatConn) close() error {
	if c.fd < 0 {
		return nil
	}
	fd := c.fd
	c.fd = -1
	return unix.Close(fd)
}

func (c *kumquatConn) send(payload []byte, fds ...int) error {
	return hostdev.SendMsgRights(c.fd, payload, 0, fds...)
}

// recv reads one SEQPACKET response into the connection's reusable scratch
// buffers. Callers must consume the returned payload and fd slices before
// issuing the next recv on the same connection.
func (c *kumquatConn) recv() ([]byte, []int, error) {
	for {
		n, oobn, _, _, err := unix.Recvmsg(c.fd, c.recvBuf[:], c.oobBuf, unix.MSG_CMSG_CLOEXEC)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return nil, nil, err
		}
		if n == 0 {
			return nil, nil, linuxerr.EPIPE
		}
		fds, err := hostdev.ParseUnixRights(c.oobBuf[:oobn], c.fdsBuf[:0])
		if err != nil {
			return nil, nil, err
		}
		return c.recvBuf[:n], fds, nil
	}
}

func (c *kumquatConn) queryCapsets() error {
	var req [8]byte
	hostdev.Put32(req[:], 0, kumquatCmdGetNumCapsets)
	if err := c.send(req[:]); err != nil {
		return err
	}
	resp, fds, err := c.recv()
	hostdev.CloseFDs(fds)
	if err != nil {
		return err
	}
	if len(resp) < 8 || hostdev.U32At(resp, 0) != kumquatRespNumCapsets {
		return fmt.Errorf("virtgpu: unexpected num_capsets response (len=%d)", len(resp))
	}
	num := hostdev.U32At(resp, 4)
	for i := range num {
		hostdev.Put32(req[:], 0, kumquatCmdGetCapsetInfo)
		hostdev.Put32(req[:], 4, i)
		if err := c.send(req[:]); err != nil {
			return err
		}
		info, fds, err := c.recv()
		hostdev.CloseFDs(fds)
		if err != nil {
			return err
		}
		if len(info) < 24 || hostdev.U32At(info, 0) != kumquatRespCapsetInfo {
			return fmt.Errorf("virtgpu: unexpected capset_info response (len=%d)", len(info))
		}
		capID := hostdev.U32At(info, 8)
		capVer := hostdev.U32At(info, 12)

		var getReq [16]byte
		hostdev.Put32(getReq[:], 0, kumquatCmdGetCapset)
		hostdev.Put32(getReq[:], 8, capID)
		hostdev.Put32(getReq[:], 12, capVer)
		if err := c.send(getReq[:]); err != nil {
			return err
		}
		capResp, fds, err := c.recv()
		hostdev.CloseFDs(fds)
		if err != nil {
			return err
		}
		if len(capResp) < 8 || hostdev.U32At(capResp, 0) != kumquatRespCapset {
			return fmt.Errorf("virtgpu: unexpected capset response (len=%d)", len(capResp))
		}
		capLen := int(hostdev.U32At(capResp, 4))
		if len(capResp) < 8+capLen {
			return fmt.Errorf("virtgpu: truncated capset payload (%d < %d)", len(capResp)-8, capLen)
		}
		data := make([]byte, capLen)
		copy(data, capResp[8:8+capLen])
		if capID < 64 {
			c.capsetMask |= 1 << capID
		}
		c.capsets[capID] = data
	}
	return nil
}

func (c *kumquatConn) ctxCreate(capsetID uint32, debugName string) (uint32, error) {
	var req [80]byte
	hostdev.Put32(req[:], 0, kumquatCmdCtxCreate)
	n := copy(req[16:80], debugName)
	hostdev.Put32(req[:], 8, uint32(n))
	hostdev.Put32(req[:], 12, capsetID)
	if err := c.send(req[:]); err != nil {
		return 0, err
	}
	resp, fds, err := c.recv()
	hostdev.CloseFDs(fds)
	if err != nil {
		return 0, err
	}
	if len(resp) < 8 || hostdev.U32At(resp, 0) != kumquatRespContextCreate {
		return 0, linuxerr.EIO
	}
	return hostdev.U32At(resp, 4), nil
}

func (c *kumquatConn) ctxDestroy(ctxID uint32) error {
	var req [8]byte
	hostdev.Put32(req[:], 0, kumquatCmdCtxDestroy)
	hostdev.Put32(req[:], 4, ctxID)
	return c.send(req[:])
}

func (c *kumquatConn) ctxAttachResource(ctxID, resID uint32) error {
	var req [16]byte
	hostdev.Put32(req[:], 0, kumquatCmdCtxAttachRes)
	hostdev.Put32(req[:], 8, ctxID)
	hostdev.Put32(req[:], 12, resID)
	return c.send(req[:])
}

func (c *kumquatConn) ctxDetachResource(ctxID, resID uint32) error {
	var req [16]byte
	hostdev.Put32(req[:], 0, kumquatCmdCtxDetachRes)
	hostdev.Put32(req[:], 8, ctxID)
	hostdev.Put32(req[:], 12, resID)
	return c.send(req[:])
}

type resourceCreate3DArgs struct {
	target, format, bind uint32
	width, height, depth uint32
	arraySize, lastLevel uint32
	nrSamples, flags     uint32
	size, stride, ctxID  uint32
}

func (c *kumquatConn) resourceCreate3D(args resourceCreate3DArgs) (resID uint32, memfd int, err error) {
	var req [60]byte
	hostdev.Put32(req[:], 0, kumquatCmdResourceCreate3D)
	hostdev.Put32(req[:], 8, args.target)
	hostdev.Put32(req[:], 12, args.format)
	hostdev.Put32(req[:], 16, args.bind)
	hostdev.Put32(req[:], 20, args.width)
	hostdev.Put32(req[:], 24, args.height)
	hostdev.Put32(req[:], 28, args.depth)
	hostdev.Put32(req[:], 32, args.arraySize)
	hostdev.Put32(req[:], 36, args.lastLevel)
	hostdev.Put32(req[:], 40, args.nrSamples)
	hostdev.Put32(req[:], 44, args.flags)
	hostdev.Put32(req[:], 48, args.size)
	hostdev.Put32(req[:], 52, args.stride)
	hostdev.Put32(req[:], 56, args.ctxID)
	if err := c.send(req[:]); err != nil {
		return 0, -1, err
	}
	resp, fds, err := c.recv()
	if err != nil {
		hostdev.CloseFDs(fds)
		return 0, -1, err
	}
	if len(resp) < 52 || hostdev.U32At(resp, 0) != kumquatRespResourceCreate || len(fds) < 1 {
		hostdev.CloseFDs(fds)
		return 0, -1, linuxerr.EIO
	}
	hostdev.CloseFDs(fds[1:])
	return hostdev.U32At(resp, 8), fds[0], nil
}

type resourceCreateBlobArgs struct {
	ctxID     uint32
	blobMem   uint32
	blobFlags uint32
	blobID    uint64
	size      uint64
}

func (c *kumquatConn) resourceCreateBlob(args resourceCreateBlobArgs) (resID uint32, fd int, handleType uint32, err error) {
	var req [40]byte
	hostdev.Put32(req[:], 0, kumquatCmdResourceCreateBlob)
	hostdev.Put32(req[:], 8, args.ctxID)
	hostdev.Put32(req[:], 12, args.blobMem)
	hostdev.Put32(req[:], 16, args.blobFlags)
	hostdev.Put64(req[:], 24, args.blobID)
	hostdev.Put64(req[:], 32, args.size)
	if err := c.send(req[:]); err != nil {
		return 0, -1, 0, err
	}
	resp, fds, err := c.recv()
	if err != nil {
		hostdev.CloseFDs(fds)
		return 0, -1, 0, err
	}
	if len(resp) < 52 || hostdev.U32At(resp, 0) != kumquatRespResourceCreate || len(fds) < 1 {
		hostdev.CloseFDs(fds)
		return 0, -1, 0, linuxerr.EIO
	}
	hostdev.CloseFDs(fds[1:])
	return hostdev.U32At(resp, 8), fds[0], hostdev.U32At(resp, 12), nil
}

type transfer3DArgs struct {
	x, y, z, w, h, d uint32
	offset           uint64
	level            uint32
	stride           uint32
	layerStride      uint32
	ctxID            uint32
	resID            uint32
}

func (c *kumquatConn) transfer3D(cmdType uint32, args transfer3DArgs, eventFD int) error {
	var req [64]byte
	hostdev.Put32(req[:], 0, cmdType)
	hostdev.Put32(req[:], 8, args.x)
	hostdev.Put32(req[:], 12, args.y)
	hostdev.Put32(req[:], 16, args.z)
	hostdev.Put32(req[:], 20, args.w)
	hostdev.Put32(req[:], 24, args.h)
	hostdev.Put32(req[:], 28, args.d)
	hostdev.Put64(req[:], 32, args.offset)
	hostdev.Put32(req[:], 40, args.level)
	hostdev.Put32(req[:], 44, args.stride)
	hostdev.Put32(req[:], 48, args.layerStride)
	hostdev.Put32(req[:], 52, args.ctxID)
	hostdev.Put32(req[:], 56, args.resID)
	return c.send(req[:], eventFD)
}

func (c *kumquatConn) submit3D(ctxID uint32, ringIdx uint8, hostFlags uint32, cmd []byte) (fenceFD int, err error) {
	if 32+len(cmd) > kumquatMaxCommandSize {
		return -1, linuxerr.EMSGSIZE
	}
	buf := c.submitBuf[:32+len(cmd)]
	clear(buf[:32])
	hostdev.Put32(buf, 0, kumquatCmdSubmit3D)
	hostdev.Put32(buf, 8, ctxID)
	hostdev.Put32(buf, 16, uint32(len(cmd)))
	hostdev.Put32(buf, 24, hostFlags)
	buf[28] = ringIdx
	copy(buf[32:], cmd)
	if err := c.send(buf); err != nil {
		return -1, err
	}
	if hostFlags&kumquatFlagFence == 0 {
		return -1, nil
	}
	resp, fds, err := c.recv()
	if err != nil {
		hostdev.CloseFDs(fds)
		return -1, err
	}
	if len(resp) < 24 || hostdev.U32At(resp, 0) != kumquatRespCmdSubmit3D || len(fds) < 1 {
		hostdev.CloseFDs(fds)
		return -1, linuxerr.EIO
	}
	hostdev.CloseFDs(fds[1:])
	return fds[0], nil
}

func (c *kumquatConn) syncCreate(flags uint32) (syncobjID uint32, carrierFD, notifyFD int, err error) {
	var req [8]byte
	hostdev.Put32(req[:], 0, kumquatCmdSyncCreate)
	hostdev.Put32(req[:], 4, flags)
	if err := c.send(req[:]); err != nil {
		return 0, -1, -1, err
	}
	resp, fds, err := c.recv()
	if err != nil {
		hostdev.CloseFDs(fds)
		return 0, -1, -1, err
	}
	if len(resp) < 8 || hostdev.U32At(resp, 0) != kumquatRespSyncCreate || len(fds) < 2 {
		hostdev.CloseFDs(fds)
		return 0, -1, -1, linuxerr.EIO
	}
	hostdev.CloseFDs(fds[2:])
	return hostdev.U32At(resp, 4), fds[0], fds[1], nil
}

func (c *kumquatConn) syncDestroy(syncobjID uint32) error {
	var req [8]byte
	hostdev.Put32(req[:], 0, kumquatCmdSyncDestroy)
	hostdev.Put32(req[:], 4, syncobjID)
	return c.send(req[:])
}

func (c *kumquatConn) syncSignalPoint(syncobjID uint32, point uint64, flags uint32, fenceFD int) error {
	var req [24]byte
	hostdev.Put32(req[:], 0, kumquatCmdSyncSignalPoint)
	hostdev.Put32(req[:], 4, flags)
	hostdev.Put32(req[:], 8, syncobjID)
	hostdev.Put64(req[:], 16, point)
	if fenceFD >= 0 {
		hostdev.Put32(req[:], 12, 1)
		return c.send(req[:], fenceFD)
	}
	return c.send(req[:])
}

func (c *kumquatConn) syncExportPoint(syncobjID uint32, point uint64) (fenceFD int, available bool, err error) {
	var req [24]byte
	hostdev.Put32(req[:], 0, kumquatCmdSyncExportPoint)
	hostdev.Put32(req[:], 8, syncobjID)
	hostdev.Put64(req[:], 16, point)
	if err := c.send(req[:]); err != nil {
		return -1, false, err
	}
	resp, fds, err := c.recv()
	if err != nil {
		hostdev.CloseFDs(fds)
		return -1, false, err
	}
	if len(resp) < 8 || hostdev.U32At(resp, 0) != kumquatRespSyncExportPoint {
		hostdev.CloseFDs(fds)
		return -1, false, linuxerr.EIO
	}
	switch hostdev.U32At(resp, 4) {
	case kumquatSyncExportSignaled:
		hostdev.CloseFDs(fds)
		return -1, true, nil
	case kumquatSyncExportHasFD:
		if len(fds) < 1 {
			return -1, false, linuxerr.EIO
		}
		hostdev.CloseFDs(fds[1:])
		return fds[0], true, nil
	case kumquatSyncExportUnavail:
		hostdev.CloseFDs(fds)
		return -1, false, nil
	default:
		hostdev.CloseFDs(fds)
		return -1, false, linuxerr.EIO
	}
}

func (c *kumquatConn) queryHostCaps() (uint32, error) {
	var req [8]byte
	hostdev.Put32(req[:], 0, kumquatCmdQueryHostCaps)
	if err := c.send(req[:]); err != nil {
		return 0, err
	}
	resp, fds, err := c.recv()
	hostdev.CloseFDs(fds)
	if err != nil {
		return 0, err
	}
	if len(resp) < 8 || hostdev.U32At(resp, 0) != kumquatRespHostCaps {
		return 0, linuxerr.EIO
	}
	return hostdev.U32At(resp, 4), nil
}

func (c *kumquatConn) asgAttachWake(ctxID, resHandle uint32) (int, error) {
	var req [16]byte
	hostdev.Put32(req[:], 0, kumquatCmdAsgAttachWake)
	hostdev.Put32(req[:], 4, ctxID)
	hostdev.Put32(req[:], 8, resHandle)
	if err := c.send(req[:]); err != nil {
		return -1, err
	}
	resp, fds, err := c.recv()
	if err != nil {
		hostdev.CloseFDs(fds)
		return -1, err
	}
	if len(resp) < 8 || hostdev.U32At(resp, 0) != kumquatRespAsgAttachWake {
		hostdev.CloseFDs(fds)
		return -1, linuxerr.EIO
	}
	if hostdev.U32At(resp, 4) != 0 || len(fds) < 1 {
		hostdev.CloseFDs(fds)
		return -1, linuxerr.ENOENT
	}
	hostdev.CloseFDs(fds[1:])
	return fds[0], nil
}

func sendOneShotSyncDestroy(socketPath string, syncobjID uint32) {
	if socketPath == "" || syncobjID == 0 {
		return
	}
	fd, err := hostdev.DialSeqpacket(socketPath)
	if err != nil {
		return
	}
	defer func() { _ = unix.Close(fd) }()
	var req [8]byte
	hostdev.Put32(req[:], 0, kumquatCmdSyncDestroy)
	hostdev.Put32(req[:], 4, syncobjID)
	_ = unix.Sendmsg(fd, req[:], nil, nil, 0)
}
