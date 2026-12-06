//go:build linux || android

package v4l2

import (
	"sync"
	"sync/atomic"

	"golang.org/x/sys/unix"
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
	tokenFD     int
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

type videoReply struct {
	opcode uint32
	data   []byte
	fds    []int
	err    error
}

// videoClient manages one bidirectional AF_UNIX SOCK_SEQPACKET connection to
// DisplayRole's <socketDir>/video server.
type videoClient struct {
	fd     atomic.Int32
	sendMu sync.Mutex
	sink   videoEventSink

	seqCounter atomic.Uint32
	pendMu     sync.Mutex
	pending    map[uint32]chan videoReply
	closed     bool

	done chan struct{}
}

func dialVideoClient(socketPath string, sink videoEventSink) (*videoClient, error) {
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	if err := unix.Connect(fd, &unix.SockaddrUnix{Name: socketPath}); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	c := &videoClient{
		sink:    sink,
		pending: make(map[uint32]chan videoReply),
		done:    make(chan struct{}),
	}
	c.fd.Store(int32(fd))
	go c.readLoop(fd)
	return c, nil
}

func (c *videoClient) close() {
	fd := int(c.fd.Swap(-1))
	if fd < 0 {
		return
	}
	_ = unix.Shutdown(fd, unix.SHUT_RDWR)
	<-c.done
	_ = unix.Close(fd)
}

func (c *videoClient) sendRaw(payload []byte, fds ...int) error {
	c.sendMu.Lock()
	defer c.sendMu.Unlock()
	fd := int(c.fd.Load())
	if fd < 0 {
		return linuxerr.EPIPE
	}
	var oob []byte
	if len(fds) > 0 {
		oob = unix.UnixRights(fds...)
	}
	for {
		err := unix.Sendmsg(fd, payload, oob, nil, unix.MSG_NOSIGNAL)
		if err == unix.EINTR {
			continue
		}
		return err
	}
}

func (c *videoClient) call(payload []byte, fds ...int) (videoReply, error) {
	seq := c.seqCounter.Add(1)
	put32(payload, 4, seq)
	ch := make(chan videoReply, 1)
	c.pendMu.Lock()
	if c.closed {
		c.pendMu.Unlock()
		return videoReply{}, linuxerr.EPIPE
	}
	c.pending[seq] = ch
	c.pendMu.Unlock()

	if err := c.sendRaw(payload, fds...); err != nil {
		c.pendMu.Lock()
		delete(c.pending, seq)
		c.pendMu.Unlock()
		return videoReply{}, err
	}
	rep, ok := <-ch
	if !ok {
		return videoReply{}, linuxerr.EPIPE
	}
	if rep.err != nil {
		closeFDs(rep.fds)
		return videoReply{}, rep.err
	}
	return rep, nil
}

func (c *videoClient) readLoop(fd int) {
	defer close(c.done)
	buf := make([]byte, 4096)
	oob := make([]byte, unix.CmsgSpace(4*4))
	for {
		n, oobn, _, _, err := unix.Recvmsg(fd, buf, oob, unix.MSG_CMSG_CLOEXEC)
		if err == unix.EINTR {
			continue
		}
		if err != nil || n == 0 {
			c.failPending(linuxerr.EPIPE)
			if c.sink != nil && c.fd.Load() >= 0 {
				c.sink.onFatalError(linuxerr.EPIPE)
			}
			return
		}
		fds, parseErr := parseRights(oob[:oobn])
		if parseErr != nil {
			continue
		}
		if n < 8 {
			closeFDs(fds)
			continue
		}
		msg := make([]byte, n)
		copy(msg, buf[:n])
		c.dispatchMessage(msg, fds)
	}
}

func (c *videoClient) dispatchMessage(msg []byte, fds []int) {
	opcode := u32At(msg, 0)
	switch opcode {
	case videoRespOK, videoRespCaps:
		seq := u32At(msg, 4)
		c.pendMu.Lock()
		ch := c.pending[seq]
		delete(c.pending, seq)
		c.pendMu.Unlock()
		if ch != nil {
			ch <- videoReply{opcode: opcode, data: msg, fds: fds}
		} else {
			closeFDs(fds)
		}
	case videoEvtInputDone:
		closeFDs(fds)
		if c.sink != nil && len(msg) >= 16 {
			c.sink.onInputDone(u32At(msg, 8), int32(u32At(msg, 12)))
		}
	case videoEvtOutputReady:
		c.dispatchOutputReady(msg, fds)
	case videoEvtSourceChange:
		closeFDs(fds)
		if c.sink != nil && len(msg) >= 52 {
			c.sink.onSourceChange(sourceChangeEvent{
				width:          u32At(msg, 8),
				height:         u32At(msg, 12),
				cropLeft:       u32At(msg, 16),
				cropTop:        u32At(msg, 20),
				cropWidth:      u32At(msg, 24),
				cropHeight:     u32At(msg, 28),
				fourcc:         u32At(msg, 32),
				colorStd:       u32At(msg, 36),
				colorXfer:      u32At(msg, 40),
				colorRange:     u32At(msg, 44),
				minCaptureBufs: u32At(msg, 48),
			})
		}
	case videoEvtEOS:
		closeFDs(fds)
		if c.sink != nil {
			c.sink.onEOS()
		}
	case videoEvtError:
		closeFDs(fds)
		if c.sink != nil && len(msg) >= 12 {
			err := errnoToError(int32(u32At(msg, 8)))
			if err == nil {
				err = linuxerr.EIO
			}
			c.sink.onFatalError(err)
		}
	default:
		closeFDs(fds)
	}
}

func (c *videoClient) dispatchOutputReady(msg []byte, fds []int) {
	if c.sink == nil || len(msg) < 84 || len(fds) < 1 {
		closeFDs(fds)
		return
	}
	tokenFD := fds[0]
	fenceFD := -1
	hasFence := u32At(msg, 80) != 0
	if hasFence && len(fds) >= 2 {
		fenceFD = fds[1]
		closeFDs(fds[2:])
	} else {
		closeFDs(fds[1:])
	}
	c.sink.onOutputReady(outputReadyEvent{
		capIndex:    u32At(msg, 8),
		frameHandle: u32At(msg, 12),
		width:       u32At(msg, 16),
		height:      u32At(msg, 20),
		strideY:     u32At(msg, 24),
		strideUV:    u32At(msg, 28),
		uvOffset:    u32At(msg, 32),
		fourcc:      u32At(msg, 36),
		ptsUs:       i64At(msg, 40),
		flags:       u32At(msg, 48),
		cropLeft:    u32At(msg, 52),
		cropTop:     u32At(msg, 56),
		cropWidth:   u32At(msg, 60),
		cropHeight:  u32At(msg, 64),
		colorStd:    u32At(msg, 68),
		colorXfer:   u32At(msg, 72),
		colorRange:  u32At(msg, 76),
		tokenFD:     tokenFD,
		fenceFD:     fenceFD,
	})
}

func (c *videoClient) failPending(err error) {
	c.pendMu.Lock()
	c.closed = true
	for seq, ch := range c.pending {
		ch <- videoReply{err: err}
		delete(c.pending, seq)
	}
	c.pendMu.Unlock()
}

func (c *videoClient) queryCaps() ([]codecCap, error) {
	var req [8]byte
	put32(req[:], 0, videoCmdQueryCaps)
	rep, err := c.call(req[:])
	if err != nil {
		return nil, err
	}
	closeFDs(rep.fds)
	if rep.opcode != videoRespCaps || len(rep.data) < 16 {
		return nil, linuxerr.EIO
	}
	count := int(u32At(rep.data, 8))
	if len(rep.data) < 16+count*16 {
		return nil, linuxerr.EIO
	}
	caps := make([]codecCap, 0, count)
	for i := range count {
		off := 16 + i*16
		caps = append(caps, codecCap{
			codecID:   u32At(rep.data, off),
			maxWidth:  u32At(rep.data, off+4),
			maxHeight: u32At(rep.data, off+8),
			flags:     u32At(rep.data, off+12),
		})
	}
	return caps, nil
}

func (c *videoClient) createDecoder(codecID, width, height, poolSize, flags uint32) error {
	var req [28]byte
	put32(req[:], 0, videoCmdCreate)
	put32(req[:], 8, codecID)
	put32(req[:], 12, width)
	put32(req[:], 16, height)
	put32(req[:], 20, poolSize)
	put32(req[:], 24, flags)
	return c.callOK(req[:])
}

func (c *videoClient) queueInput(bufIndex, offset, length, flags uint32, ptsUs int64, memfd int) error {
	var req [32]byte
	put32(req[:], 0, videoCmdQueueInput)
	put32(req[:], 8, bufIndex)
	put32(req[:], 12, offset)
	put32(req[:], 16, length)
	put32(req[:], 20, flags)
	putI64(req[:], 24, ptsUs)
	if memfd >= 0 {
		return c.sendRaw(req[:], memfd)
	}
	return c.sendRaw(req[:])
}

func (c *videoClient) queueCapture(capIndex uint32, cpuMemfd int) error {
	var req [12]byte
	put32(req[:], 0, videoCmdQueueCapture)
	put32(req[:], 8, capIndex)
	if cpuMemfd >= 0 {
		return c.sendRaw(req[:], cpuMemfd)
	}
	return c.sendRaw(req[:])
}

func (c *videoClient) releaseCapture(capIndex uint32) {
	var req [12]byte
	put32(req[:], 0, videoCmdReleaseCapture)
	put32(req[:], 8, capIndex)
	_ = c.sendRaw(req[:])
}

func (c *videoClient) flush() error {
	var req [8]byte
	put32(req[:], 0, videoCmdFlush)
	return c.callOK(req[:])
}

func (c *videoClient) drain() error {
	var req [8]byte
	put32(req[:], 0, videoCmdDrain)
	return c.callOK(req[:])
}

func (c *videoClient) readFrame(frameHandle uint32, dstFD int) error {
	var req [12]byte
	put32(req[:], 0, videoCmdReadFrame)
	put32(req[:], 8, frameHandle)
	return c.callOK(req[:], dstFD)
}

func (c *videoClient) destroy() error {
	var req [8]byte
	put32(req[:], 0, videoCmdDestroy)
	return c.callOK(req[:])
}

func (c *videoClient) callOK(req []byte, fds ...int) error {
	rep, err := c.call(req, fds...)
	if err != nil {
		return err
	}
	closeFDs(rep.fds)
	if rep.opcode != videoRespOK || len(rep.data) < 12 {
		return linuxerr.EIO
	}
	return errnoToError(int32(u32At(rep.data, 8)))
}

func parseRights(oob []byte) ([]int, error) {
	if len(oob) == 0 {
		return nil, nil
	}
	cmsgs, err := unix.ParseSocketControlMessage(oob)
	if err != nil {
		return nil, err
	}
	var fds []int
	for _, cm := range cmsgs {
		rfds, err := unix.ParseUnixRights(&cm)
		if err != nil {
			closeFDs(fds)
			return nil, err
		}
		fds = append(fds, rfds...)
	}
	return fds, nil
}

func closeFDs(fds []int) {
	for _, fd := range fds {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
	}
}
