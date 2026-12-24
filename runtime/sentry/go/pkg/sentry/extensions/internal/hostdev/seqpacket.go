//go:build linux || android

package hostdev

import (
	"bytes"
	"encoding/binary"
	"errors"
	"slices"
	"sync"
	"sync/atomic"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

// DialSeqpacket connects an AF_UNIX SOCK_SEQPACKET|SOCK_CLOEXEC socket to socketPath.
func DialSeqpacket(socketPath string) (int, error) {
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return -1, err
	}
	if err := unix.Connect(fd, &unix.SockaddrUnix{Name: socketPath}); err != nil {
		_ = unix.Close(fd)
		return -1, err
	}
	return fd, nil
}

// SendMsgRights sends payload with optional SCM_RIGHTS FDs, retrying on EINTR.
func SendMsgRights(fd int, payload []byte, flags int, fds ...int) error {
	var oob []byte
	if len(fds) > 0 {
		oob = unix.UnixRights(fds...)
	}
	for {
		err := unix.Sendmsg(fd, payload, oob, nil, flags)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		return err
	}
}

// ParseUnixRights extracts all SCM_RIGHTS FDs from oob, appending into dst.
// On error, any already-parsed FDs are closed.
func ParseUnixRights(oob []byte, dst []int) ([]int, error) {
	if len(oob) == 0 {
		return nil, nil
	}
	cmsgs, err := unix.ParseSocketControlMessage(oob)
	if err != nil {
		return nil, err
	}
	fds := dst
	for _, cm := range cmsgs {
		rfds, err := unix.ParseUnixRights(&cm)
		if err != nil {
			CloseFDs(fds)
			return nil, err
		}
		fds = append(fds, rfds...)
	}
	return fds, nil
}

// CloseFDs closes every non-negative file descriptor in fds.
func CloseFDs(fds []int) {
	for _, fd := range fds {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
	}
}

const (
	defaultSeqpacketMaxRecvSize = 4096
	defaultSeqpacketMaxRecvFDs  = 8
)

// SeqpacketReply holds one correlated response packet and any accompanying SCM_RIGHTS FDs.
type SeqpacketReply struct {
	Data []byte
	FDs  []int
	Err  error
}

// SeqpacketConfig configures a multiplexed SOCK_SEQPACKET RPC/event client.
type SeqpacketConfig struct {
	MaxRecvSize  int
	MaxRecvFDs   int
	OnMessage    func(c *SeqpacketClient, pkt []byte, fds []int)
	OnDisconnect func(unexpected bool)
}

// SeqpacketClient multiplexes correlated SOCK_SEQPACKET RPCs and unsolicited
// peer events on one persistent AF_UNIX connection.
type SeqpacketClient struct {
	cfg        SeqpacketConfig
	sendMu     sync.Mutex
	fdMu       sync.RWMutex
	fd         int
	closeOnce  sync.Once
	userClosed atomic.Bool
	closed     atomic.Bool
	nextReq    atomic.Uint32

	waitMu  sync.Mutex
	waiters map[uint32]chan SeqpacketReply
	done    chan struct{}
}

// DialSeqpacketClient dials socketPath and starts a background reader loop.
func DialSeqpacketClient(socketPath string, cfg SeqpacketConfig) (*SeqpacketClient, error) {
	fd, err := DialSeqpacket(socketPath)
	if err != nil {
		return nil, err
	}
	return NewSeqpacketClient(fd, cfg), nil
}

// NewSeqpacketClient adopts an already-connected SOCK_SEQPACKET fd.
func NewSeqpacketClient(fd int, cfg SeqpacketConfig) *SeqpacketClient {
	if cfg.MaxRecvSize <= 0 {
		cfg.MaxRecvSize = defaultSeqpacketMaxRecvSize
	}
	if cfg.MaxRecvFDs <= 0 {
		cfg.MaxRecvFDs = defaultSeqpacketMaxRecvFDs
	}
	c := &SeqpacketClient{
		cfg:     cfg,
		fd:      fd,
		waiters: make(map[uint32]chan SeqpacketReply),
		done:    make(chan struct{}),
	}
	go c.readLoop(fd)
	return c
}

// Closed reports whether the client has been closed or disconnected.
func (c *SeqpacketClient) Closed() bool { return c.closed.Load() }

// Close shuts down the socket and waits for the reader goroutine to exit.
func (c *SeqpacketClient) Close() {
	c.closeOnce.Do(func() {
		c.userClosed.Store(true)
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

// Send transmits payload with optional SCM_RIGHTS FDs without waiting for a reply.
func (c *SeqpacketClient) Send(payload []byte, fds ...int) error {
	c.sendMu.Lock()
	defer c.sendMu.Unlock()
	c.fdMu.RLock()
	defer c.fdMu.RUnlock()
	if c.fd < 0 || c.closed.Load() {
		return linuxerr.EPIPE
	}
	return SendMsgRights(c.fd, payload, unix.MSG_NOSIGNAL, fds...)
}

// Call stamps a non-zero request ID at pkt[reqIDOffset:reqIDOffset+4], sends
// pkt with optional SCM_RIGHTS FDs, and waits for DeliverReply or disconnect.
func (c *SeqpacketClient) Call(pkt []byte, reqIDOffset int, fds ...int) (SeqpacketReply, error) {
	if reqIDOffset < 0 || reqIDOffset+4 > len(pkt) {
		return SeqpacketReply{}, linuxerr.EINVAL
	}
	reqID := c.nextReq.Add(1)
	if reqID == 0 {
		reqID = c.nextReq.Add(1)
	}
	binary.LittleEndian.PutUint32(pkt[reqIDOffset:reqIDOffset+4], reqID)

	ch := make(chan SeqpacketReply, 1)
	c.waitMu.Lock()
	if c.closed.Load() {
		c.waitMu.Unlock()
		return SeqpacketReply{}, linuxerr.EPIPE
	}
	c.waiters[reqID] = ch
	c.waitMu.Unlock()

	if err := c.Send(pkt, fds...); err != nil {
		c.waitMu.Lock()
		delete(c.waiters, reqID)
		c.waitMu.Unlock()
		return SeqpacketReply{}, err
	}
	reply := <-ch
	if reply.Err != nil {
		CloseFDs(reply.FDs)
		return SeqpacketReply{}, reply.Err
	}
	return reply, nil
}

// DeliverReply clones payload/fds and wakes the Call waiting on reqID.
// Ownership of fds is always consumed.
func (c *SeqpacketClient) DeliverReply(reqID uint32, payload []byte, fds []int, replyErr error) {
	c.waitMu.Lock()
	ch := c.waiters[reqID]
	delete(c.waiters, reqID)
	c.waitMu.Unlock()
	if ch == nil {
		CloseFDs(fds)
		return
	}
	if replyErr != nil {
		CloseFDs(fds)
		ch <- SeqpacketReply{Err: replyErr}
		return
	}
	ch <- SeqpacketReply{Data: bytes.Clone(payload), FDs: slices.Clone(fds)}
}

func (c *SeqpacketClient) readLoop(fd int) {
	defer func() {
		c.failAllWaiters()
		_ = unix.Shutdown(fd, unix.SHUT_RDWR)
		c.fdMu.Lock()
		closeFD := c.fd
		c.fd = -1
		c.fdMu.Unlock()
		if closeFD >= 0 {
			_ = unix.Close(closeFD)
		}
		if c.cfg.OnDisconnect != nil {
			c.cfg.OnDisconnect(!c.userClosed.Load())
		}
		close(c.done)
	}()

	buf := make([]byte, c.cfg.MaxRecvSize)
	oob := make([]byte, unix.CmsgSpace(c.cfg.MaxRecvFDs*4))
	fdScratch := make([]int, 0, c.cfg.MaxRecvFDs)
	for {
		n, oobn, flags, _, err := unix.Recvmsg(fd, buf, oob, unix.MSG_CMSG_CLOEXEC)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil || n == 0 {
			return
		}
		fds, parseErr := ParseUnixRights(oob[:oobn], fdScratch[:0])
		if flags&(unix.MSG_TRUNC|unix.MSG_CTRUNC) != 0 {
			CloseFDs(fds)
			return
		}
		if parseErr != nil {
			CloseFDs(fds)
			continue
		}
		if c.cfg.OnMessage != nil {
			c.cfg.OnMessage(c, buf[:n], fds)
		} else {
			CloseFDs(fds)
		}
	}
}

func (c *SeqpacketClient) failAllWaiters() {
	c.waitMu.Lock()
	c.closed.Store(true)
	waiters := c.waiters
	c.waiters = make(map[uint32]chan SeqpacketReply)
	c.waitMu.Unlock()
	for _, ch := range waiters {
		ch <- SeqpacketReply{Err: linuxerr.EPIPE}
	}
}
