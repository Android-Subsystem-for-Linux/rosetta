//go:build linux || android

package bluetooth

import (
	"bytes"
	stdctx "context"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const l2capDefMTU uint16 = 672

type pendingBTConn struct {
	bdaddr   [6]byte
	addrType uint8
	mtu      uint16
	token    uint64
}

// btSocket is a protocol-agnostic proxy for BTPROTO_L2CAP and BTPROTO_RFCOMM.
// All protocol translation (ATT/GATT, SDP, LE-CoC, RFCOMM) lives on the host.
type btSocket struct {
	baseSocket

	mu            sync.Mutex
	bound         bool
	listening     bool
	connected     bool
	connecting    bool
	closed        bool
	localL2       linux.SockAddrL2
	peerL2        linux.SockAddrL2
	localRC       linux.SockAddrRC
	peerRC        linux.SockAddrRC
	imtu          uint16
	omtu          uint16
	secLevel      uint8
	secKeySize    uint8
	deferSetup    bool
	listenerID    uint64
	host          *hostdev.SeqpacketClient
	connectCancel stdctx.CancelFunc
	acceptQueue   []pendingBTConn
	stateWaiters  waiter.Queue
}

var _ socket.Socket = (*btSocket)(nil)

func newBTSocket(t *kernel.Task, stack *Stack, stype linux.SockType, protocol int) (*vfs.FileDescription, *syserr.Error) {
	s := &btSocket{
		localL2: linux.SockAddrL2{Family: linux.AF_BLUETOOTH},
		localRC: linux.SockAddrRC{Family: linux.AF_BLUETOOTH},
		imtu:    l2capDefMTU,
		omtu:    l2capDefMTU,
	}
	s.initPaired(t, stack, stype, protocol)
	fd, err := s.initSockFD(t, s)
	if err != nil {
		s.closeTransport(t)
		return nil, err
	}
	return fd, nil
}

func (s *btSocket) Release(ctx context.Context) {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	cancel := s.connectCancel
	s.connectCancel = nil
	lid := s.listenerID
	s.listenerID = 0
	host := s.host
	s.host = nil
	s.acceptQueue = nil
	s.mu.Unlock()

	if cancel != nil {
		cancel()
	}
	if lid != 0 {
		s.stack.unregisterListener(lid)
		s.stack.closeListener(lid)
	}
	if host != nil {
		host.Close()
	}
	if t := kernel.TaskFromContext(ctx); t != nil {
		t.Kernel().DeleteSocket(&s.vfsfd)
	}
	s.closeTransport(ctx)
}

func (s *btSocket) Bind(_ *kernel.Task, sockaddr []byte) *syserr.Error {
	if s.protocol == linux.BTPROTO_L2CAP {
		sa, err := parseSockAddrL2(sockaddr)
		if err != nil {
			return err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		if s.bound || s.connected {
			return syserr.ErrInvalidArgument
		}
		if isZeroBDAddr(sa.BDAddr) {
			sa.BDAddr = s.stack.controllerBDAddr()
		}
		s.localL2 = sa
		s.bound = true
		return nil
	}

	sa, err := parseSockAddrRC(sockaddr)
	if err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.bound || s.connected {
		return syserr.ErrInvalidArgument
	}
	if isZeroBDAddr(sa.BDAddr) {
		sa.BDAddr = s.stack.controllerBDAddr()
	}
	s.localRC = sa
	s.bound = true
	return nil
}

func (s *btSocket) Connect(_ *kernel.Task, sockaddr []byte, blocking bool) *syserr.Error {
	reqParams, err := s.prepareConnect(sockaddr)
	if err != nil {
		return err
	}

	cctx, ccancel := stdctx.WithTimeout(s.stack.ctx, defaultRPCBudget)
	s.mu.Lock()
	if s.closed {
		s.connecting = false
		s.mu.Unlock()
		ccancel()
		return syserr.ErrBadFD
	}
	s.connectCancel = ccancel
	s.mu.Unlock()

	finish := func() *syserr.Error {
		defer ccancel()
		err := s.executeConnect(cctx, reqParams)
		s.mu.Lock()
		s.connecting = false
		s.connectCancel = nil
		if err == nil && !s.closed {
			s.connected = true
		}
		s.mu.Unlock()
		return err
	}
	if blocking {
		return finish()
	}
	go func() {
		if err := finish(); err != nil {
			s.setLastError(int32(err.ToLinux()))
			s.stateWaiters.Notify(waiter.WritableEvents | waiter.EventErr | waiter.EventHUp)
			return
		}
		s.stateWaiters.Notify(waiter.WritableEvents)
	}()
	return syserr.ErrInProgress
}

func (s *btSocket) prepareConnect(sockaddr []byte) (connectParams, *syserr.Error) {
	if s.protocol == linux.BTPROTO_L2CAP {
		sa, err := parseSockAddrL2(sockaddr)
		if err != nil {
			return connectParams{}, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		if err := s.beginConnectLocked(); err != nil {
			return connectParams{}, err
		}
		if !s.bound {
			s.localL2.BDAddr = s.stack.controllerBDAddr()
			s.bound = true
		}
		s.peerL2 = sa
		return connectParams{
			proto:      uint16(linux.BTPROTO_L2CAP),
			bdaddrType: sa.BDAddrType,
			secLevel:   s.secLevel,
			psm:        sa.PSM,
			cid:        sa.CID,
			bdaddr:     sa.BDAddr,
		}, nil
	}

	sa, err := parseSockAddrRC(sockaddr)
	if err != nil {
		return connectParams{}, err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.beginConnectLocked(); err != nil {
		return connectParams{}, err
	}
	if !s.bound {
		s.localRC.BDAddr = s.stack.controllerBDAddr()
		s.bound = true
	}
	s.peerRC = sa
	return connectParams{
		proto:    uint16(linux.BTPROTO_RFCOMM),
		secLevel: s.secLevel,
		bdaddr:   sa.BDAddr,
		channel:  sa.Channel,
	}, nil
}

func (s *btSocket) beginConnectLocked() *syserr.Error {
	if s.connected {
		return syserr.ErrAlreadyConnected
	}
	if s.connecting {
		return syserr.ErrAlreadyInProgress
	}
	s.connecting = true
	return nil
}

func (s *btSocket) executeConnect(ctx stdctx.Context, params connectParams) *syserr.Error {
	fd, resp, serr := s.stack.connect(ctx, params)
	if serr != nil {
		return serr
	}
	return s.attachDataFD(fd, resp)
}

func (s *btSocket) attachDataFD(fd int, resp openRespData) *syserr.Error {
	kctx := s.stack.supervisorCtx()
	client := hostdev.NewSeqpacketClient(fd, hostdev.SeqpacketConfig{
		MaxRecvSize: btMaxPacketSize,
		MaxRecvFDs:  1,
		OnMessage: func(_ *hostdev.SeqpacketClient, pkt []byte, fds []int) {
			hostdev.CloseFDs(fds)
			if len(pkt) > 0 {
				s.enqueuePacket(kctx, bytes.Clone(pkt))
			}
		},
		OnDisconnect: func(unexpected bool) {
			if unexpected {
				s.setLastError(int32(linuxerr.ECONNRESET.Errno()))
			}
			s.closeKernelWrite(kctx)
		},
	})

	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		client.Close()
		return syserr.ErrBadFD
	}
	s.host = client
	if resp.mtu > 0 {
		s.imtu = resp.mtu
		s.omtu = resp.mtu
	}
	if !isZeroBDAddr(resp.peerBDAddr) {
		if s.protocol == linux.BTPROTO_L2CAP {
			s.peerL2.BDAddr = resp.peerBDAddr
			s.peerL2.BDAddrType = resp.peerAddrType
		} else {
			s.peerRC.BDAddr = resp.peerBDAddr
		}
	}
	s.mu.Unlock()
	return nil
}

func (s *btSocket) Read(ctx context.Context, dst usermem.IOSequence, opts vfs.ReadOptions) (int64, error) {
	if s.consumeDeferZeroRead(dst) {
		return 0, nil
	}
	return s.baseSocket.Read(ctx, dst, opts)
}

func (s *btSocket) RecvMsg(t *kernel.Task, dst usermem.IOSequence, flags int, haveDeadline bool, deadline ktime.Time, _ bool, _ uint64) (int, int, linux.SockAddr, uint32, socket.ControlMessages, *syserr.Error) {
	if s.consumeDeferZeroRead(dst) {
		return 0, 0, nil, 0, socket.ControlMessages{}, nil
	}
	s.mu.Lock()
	var from linux.SockAddr
	if s.protocol == linux.BTPROTO_L2CAP {
		p := s.peerL2
		from = &p
	} else {
		p := s.peerRC
		from = &p
	}
	s.mu.Unlock()
	return s.recvFromEndpoint(t, dst, flags, haveDeadline, deadline, from)
}

func (s *btSocket) Write(ctx context.Context, src usermem.IOSequence, opts vfs.WriteOptions) (int64, error) {
	if opts.Flags != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	n, err := s.sendData(ctx, src)
	return int64(n), err.ToError()
}

func (s *btSocket) SendMsg(t *kernel.Task, src usermem.IOSequence, _ []byte, _ int, _ bool, _ ktime.Time, _ socket.ControlMessages) (int, *syserr.Error) {
	return s.sendData(t, src)
}

func (s *btSocket) sendData(ctx context.Context, src usermem.IOSequence) (int, *syserr.Error) {
	payload, err := copyInPayload(ctx, src, btMaxPacketSize)
	if err != nil {
		return 0, err
	}
	s.mu.Lock()
	connected := s.connected
	host := s.host
	s.mu.Unlock()
	if !connected || host == nil {
		return 0, syserr.ErrNotConnected
	}
	if err := host.Send(payload); err != nil {
		return 0, syserr.ErrBrokenPipe
	}
	return len(payload), nil
}

func (s *btSocket) Shutdown(t *kernel.Task, _ int) *syserr.Error {
	s.mu.Lock()
	cancel := s.connectCancel
	host := s.host
	s.mu.Unlock()
	if cancel != nil {
		cancel()
	}
	if host != nil {
		host.Close()
	}
	s.closeKernelWrite(t)
	return nil
}

func (s *btSocket) Readiness(mask waiter.EventMask) waiter.EventMask {
	s.mu.Lock()
	listening := s.listening
	hasPending := len(s.acceptQueue) > 0
	connecting := s.connecting
	connected := s.connected
	s.mu.Unlock()

	if listening {
		var ready waiter.EventMask
		if hasPending {
			ready |= waiter.ReadableEvents
		}
		return ready & mask
	}
	if connecting {
		return 0
	}
	ready := s.ep.Readiness(mask)
	if connected && mask&waiter.WritableEvents != 0 {
		ready |= waiter.WritableEvents
	}
	return ready & mask
}

func (s *btSocket) EventRegister(e *waiter.Entry) error {
	s.stateWaiters.EventRegister(e)
	return s.ep.EventRegister(e)
}

func (s *btSocket) EventUnregister(e *waiter.Entry) {
	s.stateWaiters.EventUnregister(e)
	s.ep.EventUnregister(e)
}

func (s *btSocket) consumeDeferZeroRead(dst usermem.IOSequence) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.deferSetup && dst.NumBytes() == 0 {
		s.deferSetup = false
		return true
	}
	return false
}
