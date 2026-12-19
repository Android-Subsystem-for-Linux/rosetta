//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"errors"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"github.com/go-ble/ble"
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
	l2capCIDATT  uint16 = 0x0004
	l2capPSMSDP  uint16 = 0x0001
	l2capDefMTU  uint16 = 672
	maxL2CAPPDU         = 64 << 10
	l2capOptOpts        = 1
	l2capOptConn        = 2
	l2capOptLM          = 3
)

type l2capMode uint8

const (
	l2capModeNone l2capMode = iota
	l2capModeListen
	l2capModeATT
	l2capModeLocalATT
	l2capModeSDP
	l2capModeStream
)

type l2capSocket struct {
	streamSocket

	mode         l2capMode
	local        linux.SockAddrL2
	peer         linux.SockAddrL2
	listenKey    l2capListenKey
	hasListenKey bool
	imtu         uint16
	omtu         uint16

	attBridge  *attServerBridge
	localOnPDU func([]byte)
	sdp        *sdpResponder
}

var _ socket.Socket = (*l2capSocket)(nil)

func newL2CAPSocket(t *kernel.Task, stack *Stack, stype linux.SockType) (*vfs.FileDescription, *syserr.Error) {
	s := &l2capSocket{
		local: linux.SockAddrL2{Family: linux.AF_BLUETOOTH},
		imtu:  l2capDefMTU,
		omtu:  l2capDefMTU,
	}
	s.initPaired(t, stack, stype, linux.BTPROTO_L2CAP)
	fd, err := s.initSockFD(t, s)
	if err != nil {
		s.closeTransport(t)
		return nil, err
	}
	return fd, nil
}

func (s *l2capSocket) Release(ctx context.Context) {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	att := s.attBridge
	s.attBridge = nil
	streamCancel := s.streamCancel
	s.streamCancel = nil
	listenCancel := s.listenCancel
	s.listenCancel = nil
	hasKey := s.hasListenKey
	key := s.listenKey
	s.hasListenKey = false
	pending := s.acceptQueue
	s.acceptQueue = nil
	s.mu.Unlock()

	if hasKey {
		s.stack.unregisterL2CAPListener(key, s)
	}
	if att != nil {
		att.close()
	}
	s.finishRelease(ctx, listenCancel, streamCancel, pending)
}

func (s *l2capSocket) Bind(_ *kernel.Task, sockaddr []byte) *syserr.Error {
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
	s.local = sa
	s.bound = true
	return nil
}

func (s *l2capSocket) Listen(_ *kernel.Task, _ int) *syserr.Error {
	s.mu.Lock()
	if !s.bound {
		s.local.BDAddr = s.stack.controllerBDAddr()
		s.bound = true
	}
	if s.listening {
		s.mu.Unlock()
		return nil
	}
	local := s.local
	secure := s.secLevel >= 2
	s.listening = true
	s.mode = l2capModeListen
	key := l2capListenKey{psm: local.PSM, cid: local.CID, bdaddrType: local.BDAddrType}
	s.listenKey = key
	s.hasListenKey = true
	s.mu.Unlock()

	s.stack.registerL2CAPListener(key, s)

	// Dynamic LE L2CAP CoC server listens via Android listenUsingL2capChannel().
	isLECoC := local.CID == 0 && local.BDAddrType != linux.BDADDR_BREDR && (local.PSM == 0 || local.PSM >= 0x0080)
	if !isLECoC {
		return nil
	}
	assignedPSM, err := s.startHostListener(&bluetoothpb.ListenRequest{
		SessionId: s.stack.sessionID,
		Transport: bluetoothpb.StreamTransport_STREAM_TRANSPORT_L2CAP_LE,
		Secure:    secure,
	}, l2capDefMTU)
	if err != nil {
		return err
	}
	if assignedPSM != 0 {
		s.mu.Lock()
		s.local.PSM = assignedPSM
		s.mu.Unlock()
	}
	return nil
}

// injectLocalClient enqueues an in-process ATT client connection (M4 GATT
// server introspection) onto bluetoothd's listening L2CAP CID 4 socket.
func (s *l2capSocket) injectLocalClient(peer linux.SockAddrL2, onPDU func([]byte)) (func([]byte), func(), error) {
	readyCh := make(chan *l2capSocket, 1)
	s.mu.Lock()
	if s.closed || !s.listening {
		s.mu.Unlock()
		return nil, nil, errors.New("bluetooth: ATT listener is not active")
	}
	s.acceptQueue = append(s.acceptQueue, pendingConn{
		bdaddr:     peer.BDAddr,
		addrType:   peer.BDAddrType,
		mtu:        ble.MaxMTU,
		localOnPDU: onPDU,
		localReady: readyCh,
	})
	s.mu.Unlock()
	s.stateWaiters.Notify(waiter.ReadableEvents)

	accepted, ok := <-readyCh
	if !ok || accepted == nil {
		return nil, nil, errors.New("bluetooth: ATT listener closed before accept")
	}
	ctx := s.stack.kernel.SupervisorContext()
	return func(pdu []byte) { accepted.enqueuePacket(ctx, pdu) },
		func() { accepted.closeKernelWrite(ctx) },
		nil
}

func (s *l2capSocket) Accept(t *kernel.Task, peerRequested bool, flags int, blocking bool) (int32, linux.SockAddr, uint32, *syserr.Error) {
	item, err := s.dequeuePending(t, blocking)
	if err != nil {
		return 0, nil, 0, err
	}
	peer := linux.SockAddrL2{
		Family:     linux.AF_BLUETOOTH,
		PSM:        s.local.PSM,
		CID:        s.local.CID,
		BDAddr:     item.bdaddr,
		BDAddrType: item.addrType,
	}
	child := &l2capSocket{
		local: s.local,
		peer:  peer,
		imtu:  item.mtu,
		omtu:  item.mtu,
	}
	child.bound = true
	child.connected = true
	child.deferSetup = s.deferSetup
	child.initPaired(t, s.stack, s.stype, linux.BTPROTO_L2CAP)

	if item.localReady != nil {
		child.mode = l2capModeLocalATT
		child.localOnPDU = item.localOnPDU
		item.localReady <- child
	} else {
		mtu, err := child.acceptHostStream(item.streamID, l2capDefMTU)
		if err != nil {
			child.closeTransport(t)
			return 0, nil, 0, err
		}
		child.mode = l2capModeStream
		child.imtu = mtu
		child.omtu = mtu
	}

	fd, err := installAcceptedFD(t, child, &child.baseSocket, flags)
	if err != nil {
		return 0, nil, 0, err
	}
	if !peerRequested {
		return fd, nil, 0, nil
	}
	return fd, &peer, linux.SockAddrL2Size, nil
}

func (s *l2capSocket) Connect(_ *kernel.Task, sockaddr []byte, blocking bool) *syserr.Error {
	sa, err := parseSockAddrL2(sockaddr)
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
		s.local.CID = sa.CID
		s.local.BDAddrType = sa.BDAddrType
		s.bound = true
	}
	s.peer = sa
	s.connecting = true
	secure := s.secLevel >= 2
	s.mu.Unlock()

	return s.runConnect(blocking, func() *syserr.Error {
		switch {
		case sa.CID == l2capCIDATT:
			return s.connectATT(sa)
		case sa.PSM == l2capPSMSDP && sa.CID == 0:
			return s.connectSDP(sa)
		case sa.CID == 0 && sa.PSM > 0 && sa.BDAddrType != linux.BDADDR_BREDR:
			return s.connectLECoC(sa, secure)
		default:
			return syserr.ErrNotSupported
		}
	})
}

func (s *l2capSocket) connectATT(sa linux.SockAddrL2) *syserr.Error {
	addrType := peerBDAddrTypeDefault(sa.BDAddrType)
	ctx, cancel := s.stack.rpcContext()
	defer cancel()
	resp, err := s.stack.client.GattConnect(ctx, &bluetoothpb.PeerRequest{
		SessionId: s.stack.sessionID,
		Peer: &bluetoothpb.PeerAddress{
			Address:     formatBDAddr(sa.BDAddr),
			AddressType: addrTypeToProto(addrType),
		},
	})
	if err != nil {
		return syserr.ErrConnectionRefused
	}
	kctx := s.stack.kernel.SupervisorContext()
	bridge := newATTServerBridge(
		s.stack, resp.GetConnId(), sa.BDAddr, addrType, int(resp.GetMtu()), resp.GetDatabase(),
		func(pdu []byte) { s.enqueuePacket(kctx, pdu) },
		func() { s.closeKernelWrite(kctx) },
	)
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		bridge.close()
		return syserr.ErrConnectionAborted
	}
	s.mode = l2capModeATT
	s.attBridge = bridge
	s.imtu = uint16(bridge.currentMTU())
	s.omtu = uint16(bridge.currentMTU())
	s.mu.Unlock()

	s.stack.registerGattSession(resp.GetConnId(), bridge)
	s.stack.recordConnection(sa.BDAddr, addrType, true)
	return nil
}

func (s *l2capSocket) connectSDP(sa linux.SockAddrL2) *syserr.Error {
	peerAddr := formatBDAddr(sa.BDAddr)
	ctx, cancel := s.stack.rpcContext()
	defer cancel()
	resp, err := s.stack.client.FetchUuids(ctx, &bluetoothpb.PeerRequest{
		SessionId: s.stack.sessionID,
		Peer: &bluetoothpb.PeerAddress{
			Address:     peerAddr,
			AddressType: bluetoothpb.AddressType_ADDRESS_TYPE_BREDR,
		},
	})
	if err != nil {
		return syserr.ErrConnectionRefused
	}
	bindings := s.stack.registerSDPChannels(peerAddr, resp.GetUuids())
	s.mu.Lock()
	s.mode = l2capModeSDP
	s.sdp = newSDPResponder(bindings)
	s.mu.Unlock()
	return nil
}

func (s *l2capSocket) connectLECoC(sa linux.SockAddrL2, secure bool) *syserr.Error {
	mtu, err := s.dialHostStream(&bluetoothpb.StreamOpenHeader{
		SessionId: s.stack.sessionID,
		Transport: bluetoothpb.StreamTransport_STREAM_TRANSPORT_L2CAP_LE,
		Address:   formatBDAddr(sa.BDAddr),
		Psm:       uint32(sa.PSM),
		Secure:    secure,
	}, l2capDefMTU)
	if err != nil {
		return err
	}
	s.mu.Lock()
	s.mode = l2capModeStream
	s.imtu = mtu
	s.omtu = mtu
	s.mu.Unlock()
	return nil
}

func (s *l2capSocket) Read(ctx context.Context, dst usermem.IOSequence, opts vfs.ReadOptions) (int64, error) {
	if s.consumeDeferZeroRead(dst) {
		return 0, nil
	}
	return s.baseSocket.Read(ctx, dst, opts)
}

func (s *l2capSocket) Write(ctx context.Context, src usermem.IOSequence, opts vfs.WriteOptions) (int64, error) {
	if opts.Flags != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	n, err := s.sendData(ctx, src)
	return int64(n), err.ToError()
}

func (s *l2capSocket) SendMsg(t *kernel.Task, src usermem.IOSequence, _ []byte, _ int, _ bool, _ ktime.Time, _ socket.ControlMessages) (int, *syserr.Error) {
	return s.sendData(t, src)
}

func (s *l2capSocket) sendData(ctx context.Context, src usermem.IOSequence) (int, *syserr.Error) {
	payload, err := copyInPayload(ctx, src, maxL2CAPPDU)
	if err != nil {
		return 0, err
	}
	s.mu.Lock()
	mode := s.mode
	att := s.attBridge
	localOnPDU := s.localOnPDU
	sdp := s.sdp
	s.mu.Unlock()

	switch mode {
	case l2capModeATT:
		if att == nil {
			return 0, syserr.ErrNotConnected
		}
		att.handlePDU(payload)
		return len(payload), nil
	case l2capModeLocalATT:
		if localOnPDU == nil {
			return 0, syserr.ErrNotConnected
		}
		localOnPDU(payload)
		return len(payload), nil
	case l2capModeSDP:
		if sdp == nil {
			return 0, syserr.ErrNotConnected
		}
		if rsp := sdp.handlePDU(payload); len(rsp) > 0 {
			s.enqueuePacket(ctx, rsp)
		}
		return len(payload), nil
	case l2capModeStream:
		return s.sendStreamPayload(payload)
	default:
		return 0, syserr.ErrNotConnected
	}
}

func (s *l2capSocket) RecvMsg(t *kernel.Task, dst usermem.IOSequence, flags int, haveDeadline bool, deadline ktime.Time, _ bool, _ uint64) (int, int, linux.SockAddr, uint32, socket.ControlMessages, *syserr.Error) {
	if s.consumeDeferZeroRead(dst) {
		return 0, 0, nil, 0, socket.ControlMessages{}, nil
	}
	s.mu.Lock()
	peer := s.peer
	s.mu.Unlock()
	return s.recvFromEndpoint(t, dst, flags, haveDeadline, deadline, &peer)
}

func (s *l2capSocket) GetSockName(*kernel.Task) (linux.SockAddr, uint32, *syserr.Error) {
	s.mu.Lock()
	sa := s.local
	s.mu.Unlock()
	return &sa, linux.SockAddrL2Size, nil
}

func (s *l2capSocket) GetPeerName(*kernel.Task) (linux.SockAddr, uint32, *syserr.Error) {
	s.mu.Lock()
	if !s.connected {
		s.mu.Unlock()
		return nil, 0, syserr.ErrNotConnected
	}
	sa := s.peer
	s.mu.Unlock()
	return &sa, linux.SockAddrL2Size, nil
}

func (s *l2capSocket) GetSockOpt(_ *kernel.Task, level, name int, _ hostarch.Addr, _ int) (marshal.Marshallable, *syserr.Error) {
	if level == linux.SOL_SOCKET {
		return s.getCommonSockOpt(name)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	switch level {
	case linux.SOL_BLUETOOTH:
		if val, err := s.getCommonBTOptLocked(name); err == nil {
			return val, nil
		}
		return s.getL2CAPBTOptLocked(name)
	case linux.SOL_L2CAP:
		return s.getL2CAPOptLocked(name)
	}
	return nil, syserr.ErrProtocolNotAvailable
}

func (s *l2capSocket) getL2CAPBTOptLocked(name int) (marshal.Marshallable, *syserr.Error) {
	switch name {
	case btOptSndMTU:
		v := primitive.Uint16(s.omtu)
		return &v, nil
	case btOptRcvMTU:
		v := primitive.Uint16(s.imtu)
		return &v, nil
	case btOptPHY:
		v := primitive.Uint32(0x00000018) // LE 1M TX | RX
		return &v, nil
	case btOptMode:
		v := primitive.Uint8(0x03) // BT_MODE_LE_FLOWCTL
		return &v, nil
	default:
		return nil, syserr.ErrProtocolNotAvailable
	}
}

func (s *l2capSocket) getL2CAPOptLocked(name int) (marshal.Marshallable, *syserr.Error) {
	switch name {
	case l2capOptOpts:
		// struct l2cap_options: omtu(u16), imtu(u16), flush_to(u16), mode(u8),
		// fcs(u8), max_tx(u8), txwin_size(u16) + 1 pad = 12 bytes.
		out := make(primitive.ByteSlice, 12)
		binary.LittleEndian.PutUint16(out[0:2], s.omtu)
		binary.LittleEndian.PutUint16(out[2:4], s.imtu)
		binary.LittleEndian.PutUint16(out[4:6], 0xFFFF)
		return &out, nil
	case l2capOptConn:
		out := make(primitive.ByteSlice, 6)
		binary.LittleEndian.PutUint16(out[0:2], 1)
		return &out, nil
	case l2capOptLM:
		var v primitive.Int32
		return &v, nil
	default:
		return nil, syserr.ErrProtocolNotAvailable
	}
}

func (s *l2capSocket) SetSockOpt(_ *kernel.Task, level, name int, opt []byte) *syserr.Error {
	if level == linux.SOL_SOCKET {
		return s.setCommonSockOpt(name, opt)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	switch level {
	case linux.SOL_BLUETOOTH:
		if err := s.setCommonBTOptLocked(name, opt); err != syserr.ErrProtocolNotAvailable {
			return err
		}
		switch name {
		case btOptRcvMTU:
			if len(opt) < 2 {
				return syserr.ErrInvalidArgument
			}
			s.imtu = binary.LittleEndian.Uint16(opt)
			return nil
		case btOptSndMTU:
			if len(opt) < 2 {
				return syserr.ErrInvalidArgument
			}
			s.omtu = binary.LittleEndian.Uint16(opt)
			return nil
		case btOptFlush, btOptPower, btOptPHY, btOptMode:
			return nil
		}
	case linux.SOL_L2CAP:
		switch name {
		case l2capOptOpts:
			if len(opt) >= 4 {
				s.omtu = binary.LittleEndian.Uint16(opt[0:2])
				s.imtu = binary.LittleEndian.Uint16(opt[2:4])
			}
			return nil
		case l2capOptLM:
			return nil
		}
	}
	return syserr.ErrProtocolNotAvailable
}
