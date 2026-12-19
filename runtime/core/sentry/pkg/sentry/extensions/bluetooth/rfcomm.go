//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"fmt"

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
)

const (
	rfcommOptConnInfo = 2
	rfcommOptLM       = 3
	maxRFCOMMChunk    = 32 << 10
)

type rfcommSocket struct {
	streamSocket

	local linux.SockAddrRC
	peer  linux.SockAddrRC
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

	s.finishRelease(ctx, listenCancel, streamCancel, nil)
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

	_, err := s.startHostListener(&bluetoothpb.ListenRequest{
		SessionId:   s.stack.sessionID,
		Transport:   bluetoothpb.StreamTransport_STREAM_TRANSPORT_RFCOMM,
		Uuid:        sppUUID,
		ServiceName: fmt.Sprintf("ASL Serial %d", ch),
		Secure:      secure,
	}, 0)
	return err
}

func (s *rfcommSocket) Accept(t *kernel.Task, peerRequested bool, flags int, blocking bool) (int32, linux.SockAddr, uint32, *syserr.Error) {
	item, err := s.dequeuePending(t, blocking)
	if err != nil {
		return 0, nil, 0, err
	}
	peer := linux.SockAddrRC{
		Family:  linux.AF_BLUETOOTH,
		BDAddr:  item.bdaddr,
		Channel: s.local.Channel,
	}
	child := &rfcommSocket{
		local: s.local,
		peer:  peer,
	}
	child.bound = true
	child.connected = true
	child.deferSetup = s.deferSetup
	child.initPaired(t, s.stack, s.stype, linux.BTPROTO_RFCOMM)

	if _, err := child.acceptHostStream(item.streamID, 0); err != nil {
		child.closeTransport(t)
		return 0, nil, 0, err
	}
	fd, err := installAcceptedFD(t, child, &child.baseSocket, flags)
	if err != nil {
		return 0, nil, 0, err
	}
	if !peerRequested {
		return fd, nil, 0, nil
	}
	return fd, &peer, linux.SockAddrRCSize, nil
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

	return s.runConnect(blocking, func() *syserr.Error {
		peerAddr := formatBDAddr(sa.BDAddr)
		uuid := s.stack.lookupRFCOMMUUID(peerAddr, sa.Channel)
		if uuid == "" {
			return syserr.ErrConnectionRefused
		}
		_, err := s.dialHostStream(&bluetoothpb.StreamOpenHeader{
			SessionId: s.stack.sessionID,
			Transport: bluetoothpb.StreamTransport_STREAM_TRANSPORT_RFCOMM,
			Address:   peerAddr,
			Uuid:      uuid,
			Secure:    secure,
		}, 0)
		return err
	})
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
	return s.sendStreamPayload(payload)
}

func (s *rfcommSocket) RecvMsg(t *kernel.Task, dst usermem.IOSequence, flags int, haveDeadline bool, deadline ktime.Time, _ bool, _ uint64) (int, int, linux.SockAddr, uint32, socket.ControlMessages, *syserr.Error) {
	s.mu.Lock()
	peer := s.peer
	s.mu.Unlock()
	return s.recvFromEndpoint(t, dst, flags, haveDeadline, deadline, &peer)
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
		return s.getCommonBTOptLocked(name)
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
		return s.setCommonBTOptLocked(name, opt)
	case linux.SOL_RFCOMM:
		if name == rfcommOptLM {
			return nil
		}
	}
	return syserr.ErrProtocolNotAvailable
}
