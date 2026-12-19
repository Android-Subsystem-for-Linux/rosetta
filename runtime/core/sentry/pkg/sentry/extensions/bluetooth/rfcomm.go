//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"sync"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/marshal"
	"gvisor.dev/gvisor/pkg/marshal/primitive"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	rfcommOptConnInfo = 2
	rfcommOptLM       = 3
	maxRFCOMMChunk    = 32 << 10
)

type pendingRFCOMMConn struct {
	peer     linux.SockAddrRC
	streamID string
}

type rfcommSocket struct {
	baseSocket

	mu           sync.Mutex
	local        linux.SockAddrRC
	peer         linux.SockAddrRC
	bound        bool
	listening    bool
	connected    bool
	connecting   bool
	closed       bool
	secLevel     uint8
	deferSetup   bool
	streamCancel stdctx.CancelFunc
	streamTx     func([]byte) error
	streamMu     sync.Mutex

	listenCancel stdctx.CancelFunc
	acceptQueue  []pendingRFCOMMConn
	stateWaiters waiter.Queue
}

var _ socket.Socket = (*rfcommSocket)(nil)

func newRFCOMMSocket(t *kernel.Task, stack *Stack, stype linux.SockType) (*vfs.FileDescription, *syserr.Error) {
	s := &rfcommSocket{
		local: linux.SockAddrRC{Family: linux.AF_BLUETOOTH},
	}
	s.initPaired(t, stack, stype, linux.BTPROTO_RFCOMM)
	fd, err := s.initSockFD(t, s)
	if err != nil {
		s.closeTransport(t)
		return nil, err
	}
	return fd, nil
}

func (s *rfcommSocket) Release(ctx context.Context) {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	streamCancel := s.streamCancel
	s.streamCancel = nil
	listenCancel := s.listenCancel
	s.listenCancel = nil
	s.acceptQueue = nil
	s.mu.Unlock()

	if listenCancel != nil {
		listenCancel()
	}
	if streamCancel != nil {
		streamCancel()
	}
	if t := kernel.TaskFromContext(ctx); t != nil {
		t.Kernel().DeleteSocket(&s.vfsfd)
	}
	s.closeTransport(ctx)
}

func (s *rfcommSocket) Bind(_ *kernel.Task, sockaddr []byte) *syserr.Error {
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
	if sa.Channel == 0 {
		sa.Channel = 1
	}
	s.local = sa
	s.bound = true
	return nil
}

func (s *rfcommSocket) Listen(_ *kernel.Task, _ int) *syserr.Error {
	s.mu.Lock()
	if !s.bound {
		s.local.BDAddr = s.stack.controllerBDAddr()
		s.local.Channel = 1
		s.bound = true
	}
	if s.listening {
		s.mu.Unlock()
		return nil
	}
	ch := s.local.Channel
	secure := s.secLevel >= 2
	s.listening = true
	s.mu.Unlock()

	lctx, lcancel := stdctx.WithCancel(s.stack.ctx)
	stream, err := s.stack.client.ListenStream(lctx, &bluetoothpb.ListenRequest{
		SessionId:   s.stack.sessionID,
		Transport:   bluetoothpb.StreamTransport_STREAM_TRANSPORT_RFCOMM,
		Uuid:        sppUUID,
		ServiceName: fmt.Sprintf("ASL Serial %d", ch),
		Secure:      secure,
	})
	if err != nil {
		lcancel()
		return syserr.ErrNotSupported
	}
	if _, err := stream.Recv(); err != nil {
		lcancel()
		return syserr.ErrNotSupported
	}
	s.mu.Lock()
	s.listenCancel = lcancel
	s.mu.Unlock()

	go s.runHostListener(stream, ch)
	return nil
}

func (s *rfcommSocket) runHostListener(stream bluetoothpb.BluetoothHost_ListenStreamClient, ch uint8) {
	for {
		ev, err := stream.Recv()
		if err != nil {
			s.stateWaiters.Notify(waiter.EventHUp | waiter.ReadableEvents)
			return
		}
		inc := ev.GetConnection()
		if inc == nil {
			continue
		}
		bd, _ := parseBDAddr(inc.GetRemoteAddress())
		s.mu.Lock()
		if s.closed {
			s.mu.Unlock()
			return
		}
		s.acceptQueue = append(s.acceptQueue, pendingRFCOMMConn{
			peer: linux.SockAddrRC{
				Family:  linux.AF_BLUETOOTH,
				BDAddr:  bd,
				Channel: ch,
			},
			streamID: inc.GetStreamId(),
		})
		s.mu.Unlock()
		s.stateWaiters.Notify(waiter.ReadableEvents)
	}
}

func (s *rfcommSocket) Accept(t *kernel.Task, peerRequested bool, flags int, blocking bool) (int32, linux.SockAddr, uint32, *syserr.Error) {
	item, err := s.dequeuePending(t, blocking)
	if err != nil {
		return 0, nil, 0, err
	}
	child := &rfcommSocket{
		local:      s.local,
		peer:       item.peer,
		bound:      true,
		connected:  true,
		deferSetup: s.deferSetup,
	}
	child.initPaired(t, s.stack, s.stype, linux.BTPROTO_RFCOMM)
	if err := child.attachAcceptedStream(item.streamID); err != nil {
		child.closeTransport(t)
		return 0, nil, 0, err
	}
	fdDesc, err := child.initSockFD(t, child)
	if err != nil {
		child.Release(t)
		return 0, nil, 0, err
	}
	defer fdDesc.DecRef(t)
	if flags&linux.SOCK_NONBLOCK != 0 {
		_ = fdDesc.SetStatusFlags(t, t.Credentials(), linux.SOCK_NONBLOCK)
	}
	fd, e := t.NewFDFrom(0, fdDesc, kernel.FDFlags{CloseOnExec: flags&linux.SOCK_CLOEXEC != 0})
	if e != nil {
		return 0, nil, 0, syserr.FromError(e)
	}
	t.Kernel().RecordSocket(fdDesc)

	var peerAddr linux.SockAddr
	var peerLen uint32
	if peerRequested {
		cp := item.peer
		peerAddr = &cp
		peerLen = linux.SockAddrRCSize
	}
	return fd, peerAddr, peerLen, nil
}

func (s *rfcommSocket) dequeuePending(t *kernel.Task, blocking bool) (pendingRFCOMMConn, *syserr.Error) {
	for {
		s.mu.Lock()
		if !s.listening {
			s.mu.Unlock()
			return pendingRFCOMMConn{}, syserr.ErrInvalidArgument
		}
		if len(s.acceptQueue) > 0 {
			item := s.acceptQueue[0]
			s.acceptQueue = s.acceptQueue[1:]
			s.mu.Unlock()
			return item, nil
		}
		s.mu.Unlock()
		if !blocking {
			return pendingRFCOMMConn{}, syserr.ErrWouldBlock
		}
		e, ch := waiter.NewChannelEntry(waiter.ReadableEvents | waiter.EventHUp)
		s.stateWaiters.EventRegister(&e)
		blockErr := t.Block(ch)
		s.stateWaiters.EventUnregister(&e)
		if blockErr != nil {
			return pendingRFCOMMConn{}, syserr.FromError(blockErr)
		}
	}
}

func (s *rfcommSocket) Connect(_ *kernel.Task, sockaddr []byte, blocking bool) *syserr.Error {
	sa, err := parseSockAddrRC(sockaddr)
	if err != nil {
		return err
	}
	s.mu.Lock()
	if s.connected {
		s.mu.Unlock()
		return syserr.ErrAlreadyConnected
	}
	if s.connecting {
		s.mu.Unlock()
		return syserr.ErrAlreadyInProgress
	}
	if !s.bound {
		s.local.BDAddr = s.stack.controllerBDAddr()
		s.bound = true
	}
	s.peer = sa
	s.connecting = true
	secure := s.secLevel >= 2
	s.mu.Unlock()

	if blocking {
		return s.performConnect(sa, secure)
	}
	go func() {
		connErr := s.performConnect(sa, secure)
		if connErr != nil {
			s.setLastError(int32(connErr.ToLinux()))
			s.stateWaiters.Notify(waiter.WritableEvents | waiter.EventErr | waiter.EventHUp)
			return
		}
		s.stateWaiters.Notify(waiter.WritableEvents)
	}()
	return syserr.ErrInProgress
}

func (s *rfcommSocket) performConnect(sa linux.SockAddrRC, secure bool) *syserr.Error {
	peerAddr := formatBDAddr(sa.BDAddr)
	uuid := s.stack.lookupRFCOMMUUID(peerAddr, sa.Channel)
	if uuid == "" {
		s.finishConnect(false)
		return syserr.ErrConnectionRefused
	}
	sctx, scancel := stdctx.WithCancel(s.stack.ctx)
	stream, err := s.stack.client.OpenStream(sctx)
	if err != nil {
		scancel()
		s.finishConnect(false)
		return syserr.ErrConnectionRefused
	}
	if err := stream.Send(&bluetoothpb.StreamChunk{
		Kind: &bluetoothpb.StreamChunk_Open{
			Open: &bluetoothpb.StreamOpenHeader{
				SessionId: s.stack.sessionID,
				Transport: bluetoothpb.StreamTransport_STREAM_TRANSPORT_RFCOMM,
				Address:   peerAddr,
				Uuid:      uuid,
				Secure:    secure,
			},
		},
	}); err != nil {
		scancel()
		s.finishConnect(false)
		return syserr.ErrConnectionRefused
	}
	first, err := stream.Recv()
	if err != nil || first.GetReady() == nil {
		scancel()
		s.finishConnect(false)
		return syserr.ErrConnectionRefused
	}
	s.attachStream(scancel, stream)
	s.finishConnect(true)
	return nil
}

func (s *rfcommSocket) attachAcceptedStream(streamID string) *syserr.Error {
	sctx, scancel := stdctx.WithCancel(s.stack.ctx)
	stream, err := s.stack.client.AcceptStream(sctx)
	if err != nil {
		scancel()
		return syserr.ErrConnectionAborted
	}
	if err := stream.Send(&bluetoothpb.StreamChunk{
		Kind: &bluetoothpb.StreamChunk_Accept{
			Accept: &bluetoothpb.StreamAcceptHeader{
				SessionId: s.stack.sessionID,
				StreamId:  streamID,
			},
		},
	}); err != nil {
		scancel()
		return syserr.ErrConnectionAborted
	}
	first, err := stream.Recv()
	if err != nil || first.GetReady() == nil {
		scancel()
		return syserr.ErrConnectionAborted
	}
	s.attachStream(scancel, stream)
	return nil
}

func (s *rfcommSocket) finishConnect(ok bool) {
	s.mu.Lock()
	s.connecting = false
	if ok {
		s.connected = true
	}
	s.mu.Unlock()
}

func (s *rfcommSocket) attachStream(scancel stdctx.CancelFunc, stream bidiChunkStream) {
	s.mu.Lock()
	s.streamCancel = scancel
	s.streamTx = func(data []byte) error {
		s.streamMu.Lock()
		defer s.streamMu.Unlock()
		return stream.Send(&bluetoothpb.StreamChunk{
			Kind: &bluetoothpb.StreamChunk_Data{Data: data},
		})
	}
	s.mu.Unlock()

	kctx := s.stack.kernel.SupervisorContext()
	go func() {
		defer s.closeKernelWrite(kctx)
		for {
			chunk, err := stream.Recv()
			if err != nil {
				if !errors.Is(err, io.EOF) {
					s.setLastError(int32(linuxerr.ECONNRESET.Errno()))
				}
				return
			}
			if data := chunk.GetData(); len(data) > 0 {
				if !s.enqueuePacket(kctx, data) {
					return
				}
			}
		}
	}()
}

func (s *rfcommSocket) Shutdown(t *kernel.Task, _ int) *syserr.Error {
	s.mu.Lock()
	cancel := s.streamCancel
	s.mu.Unlock()
	if cancel != nil {
		cancel()
	}
	s.closeKernelWrite(t)
	return nil
}

func (s *rfcommSocket) Write(ctx context.Context, src usermem.IOSequence, opts vfs.WriteOptions) (int64, error) {
	if opts.Flags != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	n, err := s.sendData(ctx, src)
	return int64(n), err.ToError()
}

func (s *rfcommSocket) SendMsg(t *kernel.Task, src usermem.IOSequence, _ []byte, _ int, _ bool, _ ktime.Time, _ socket.ControlMessages) (int, *syserr.Error) {
	return s.sendData(t, src)
}

func (s *rfcommSocket) sendData(ctx context.Context, src usermem.IOSequence) (int, *syserr.Error) {
	payload, err := copyInPayload(ctx, src, maxRFCOMMChunk)
	if err != nil {
		return 0, err
	}
	s.mu.Lock()
	tx := s.streamTx
	s.mu.Unlock()
	if tx == nil {
		return 0, syserr.ErrNotConnected
	}
	if sendErr := tx(payload); sendErr != nil {
		return 0, syserr.ErrBrokenPipe
	}
	return len(payload), nil
}

func (s *rfcommSocket) RecvMsg(t *kernel.Task, dst usermem.IOSequence, flags int, haveDeadline bool, deadline ktime.Time, _ bool, _ uint64) (int, int, linux.SockAddr, uint32, socket.ControlMessages, *syserr.Error) {
	s.mu.Lock()
	peer := s.peer
	s.mu.Unlock()
	return s.recvFromEndpoint(t, dst, flags, haveDeadline, deadline, &peer)
}

func (s *rfcommSocket) Readiness(mask waiter.EventMask) waiter.EventMask {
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

func (s *rfcommSocket) EventRegister(e *waiter.Entry) error {
	s.stateWaiters.EventRegister(e)
	return s.ep.EventRegister(e)
}

func (s *rfcommSocket) EventUnregister(e *waiter.Entry) {
	s.stateWaiters.EventUnregister(e)
	s.ep.EventUnregister(e)
}

func (s *rfcommSocket) GetSockName(*kernel.Task) (linux.SockAddr, uint32, *syserr.Error) {
	s.mu.Lock()
	sa := s.local
	s.mu.Unlock()
	return &sa, linux.SockAddrRCSize, nil
}

func (s *rfcommSocket) GetPeerName(*kernel.Task) (linux.SockAddr, uint32, *syserr.Error) {
	s.mu.Lock()
	if !s.connected {
		s.mu.Unlock()
		return nil, 0, syserr.ErrNotConnected
	}
	sa := s.peer
	s.mu.Unlock()
	return &sa, linux.SockAddrRCSize, nil
}

func (s *rfcommSocket) GetSockOpt(_ *kernel.Task, level, name int, _ hostarch.Addr, _ int) (marshal.Marshallable, *syserr.Error) {
	if level == linux.SOL_SOCKET {
		return s.getCommonSockOpt(name)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	switch level {
	case linux.SOL_BLUETOOTH:
		switch name {
		case btOptSec:
			out := primitive.ByteSlice{s.secLevel, 0}
			return &out, nil
		case btOptDefer:
			var v primitive.Int32
			if s.deferSetup {
				v = 1
			}
			return &v, nil
		}
	case linux.SOL_RFCOMM:
		switch name {
		case rfcommOptConnInfo:
			out := make(primitive.ByteSlice, 6)
			binary.LittleEndian.PutUint16(out[0:2], 1)
			return &out, nil
		case rfcommOptLM:
			var v primitive.Int32
			return &v, nil
		}
	}
	return nil, syserr.ErrProtocolNotAvailable
}

func (s *rfcommSocket) SetSockOpt(_ *kernel.Task, level, name int, opt []byte) *syserr.Error {
	if level == linux.SOL_SOCKET {
		return s.setCommonSockOpt(name, opt)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	switch level {
	case linux.SOL_BLUETOOTH:
		switch name {
		case btOptSec:
			if len(opt) >= 1 {
				s.secLevel = opt[0]
			}
			return nil
		case btOptDefer:
			if len(opt) < sizeOfInt32 {
				return syserr.ErrInvalidArgument
			}
			s.deferSetup = binary.LittleEndian.Uint32(opt) != 0
			return nil
		}
	case linux.SOL_RFCOMM:
		if name == rfcommOptLM {
			return nil
		}
	}
	return syserr.ErrProtocolNotAvailable
}
