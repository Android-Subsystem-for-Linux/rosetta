//go:build linux || android

package bluetooth

import (
	stdctx "context"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/waiter"
)

func (s *btSocket) Listen(_ *kernel.Task, _ int) *syserr.Error {
	s.mu.Lock()
	if s.listening {
		s.mu.Unlock()
		return nil
	}
	if !s.bound {
		if s.protocol == linux.BTPROTO_L2CAP {
			s.localL2.BDAddr = s.stack.controllerBDAddr()
		} else {
			s.localRC.BDAddr = s.stack.controllerBDAddr()
			s.localRC.Channel = 1
		}
		s.bound = true
	}
	params := listenParams{
		proto:    uint16(s.protocol),
		secLevel: s.secLevel,
	}
	if s.protocol == linux.BTPROTO_L2CAP {
		params.psm = s.localL2.PSM
		params.cid = s.localL2.CID
	} else {
		params.channel = s.localRC.Channel
	}
	s.mu.Unlock()

	ctx, cancel := stdctx.WithTimeout(s.stack.ctx, defaultRPCBudget)
	defer cancel()
	listenerID, assignedPSM, serr := s.stack.listen(ctx, params)
	if serr != nil {
		return serr
	}

	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		s.stack.closeListener(listenerID)
		return syserr.ErrBadFD
	}
	if s.listening {
		s.mu.Unlock()
		s.stack.closeListener(listenerID)
		return nil
	}
	if s.protocol == linux.BTPROTO_L2CAP && assignedPSM != 0 {
		s.localL2.PSM = assignedPSM
	}
	s.listenerID = listenerID
	s.listening = true
	s.mu.Unlock()

	s.stack.registerListener(listenerID, s)
	s.mu.Lock()
	closed := s.closed
	s.mu.Unlock()
	if closed {
		s.stack.unregisterListener(listenerID)
	}
	return nil
}

func (s *btSocket) enqueueIncoming(peer [6]byte, peerAddrType uint8, mtu uint16, token uint64) {
	if mtu == 0 {
		mtu = l2capDefMTU
	}
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.acceptQueue = append(s.acceptQueue, pendingBTConn{
		bdaddr:   peer,
		addrType: peerAddrType,
		mtu:      mtu,
		token:    token,
	})
	s.mu.Unlock()
	s.stateWaiters.Notify(waiter.ReadableEvents)
}

func (s *btSocket) Accept(t *kernel.Task, peerRequested bool, flags int, blocking bool) (int32, linux.SockAddr, uint32, *syserr.Error) {
	item, err := s.dequeuePending(t, blocking)
	if err != nil {
		return 0, nil, 0, err
	}

	s.mu.Lock()
	child := &btSocket{
		bound:      true,
		connected:  true,
		localL2:    s.localL2,
		localRC:    s.localRC,
		imtu:       item.mtu,
		omtu:       item.mtu,
		secLevel:   s.secLevel,
		deferSetup: s.deferSetup,
	}
	s.mu.Unlock()

	child.peerL2 = linux.SockAddrL2{
		Family:     linux.AF_BLUETOOTH,
		PSM:        child.localL2.PSM,
		BDAddr:     item.bdaddr,
		CID:        child.localL2.CID,
		BDAddrType: item.addrType,
	}
	child.peerRC = linux.SockAddrRC{
		Family:  linux.AF_BLUETOOTH,
		BDAddr:  item.bdaddr,
		Channel: child.localRC.Channel,
	}
	child.initPaired(t, s.stack, s.stype, s.protocol)

	ctx, cancel := stdctx.WithTimeout(s.stack.ctx, defaultRPCBudget)
	defer cancel()
	fd, resp, serr := s.stack.accept(ctx, item.token)
	if serr != nil {
		child.closeTransport(t)
		return 0, nil, 0, serr
	}
	if serr := child.attachDataFD(fd, resp); serr != nil {
		child.closeTransport(t)
		return 0, nil, 0, serr
	}

	fdNum, err := installAcceptedFD(t, child, &child.baseSocket, flags)
	if err != nil {
		return 0, nil, 0, err
	}
	if !peerRequested {
		return fdNum, nil, 0, nil
	}
	if s.protocol == linux.BTPROTO_L2CAP {
		sa := child.peerL2
		return fdNum, &sa, linux.SockAddrL2Size, nil
	}
	sa := child.peerRC
	return fdNum, &sa, linux.SockAddrRCSize, nil
}

func (s *btSocket) dequeuePending(t *kernel.Task, blocking bool) (pendingBTConn, *syserr.Error) {
	for {
		s.mu.Lock()
		if !s.listening {
			s.mu.Unlock()
			return pendingBTConn{}, syserr.ErrInvalidArgument
		}
		if len(s.acceptQueue) > 0 {
			item := s.acceptQueue[0]
			s.acceptQueue = s.acceptQueue[1:]
			s.mu.Unlock()
			return item, nil
		}
		s.mu.Unlock()
		if !blocking {
			return pendingBTConn{}, syserr.ErrWouldBlock
		}
		e, ch := waiter.NewChannelEntry(waiter.ReadableEvents | waiter.EventHUp)
		s.stateWaiters.EventRegister(&e)
		blockErr := t.Block(ch)
		s.stateWaiters.EventUnregister(&e)
		if blockErr != nil {
			return pendingBTConn{}, syserr.FromError(blockErr)
		}
	}
}

func installAcceptedFD(t *kernel.Task, child vfs.FileDescriptionImpl, childBase *baseSocket, flags int) (int32, *syserr.Error) {
	fdDesc, err := childBase.initSockFD(t, child)
	if err != nil {
		child.Release(t)
		return 0, err
	}
	defer fdDesc.DecRef(t)
	if flags&linux.SOCK_NONBLOCK != 0 {
		_ = fdDesc.SetStatusFlags(t, t.Credentials(), linux.SOCK_NONBLOCK)
	}
	fd, e := t.NewFDFrom(0, fdDesc, kernel.FDFlags{CloseOnExec: flags&linux.SOCK_CLOEXEC != 0})
	if e != nil {
		return 0, syserr.FromError(e)
	}
	t.Kernel().RecordSocket(fdDesc)
	return fd, nil
}
