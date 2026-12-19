//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"encoding/binary"
	"errors"
	"io"
	"sync"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/marshal"
	"gvisor.dev/gvisor/pkg/marshal/primitive"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	btOptSec    = 4
	btOptDefer  = 7
	btOptFlush  = 8
	btOptPower  = 9
	btOptSndMTU = 12
	btOptRcvMTU = 13
	btOptPHY    = 14
	btOptMode   = 15
)

type bidiChunkStream interface {
	Send(*bluetoothpb.StreamChunk) error
	Recv() (*bluetoothpb.StreamChunk, error)
}

type pendingConn struct {
	bdaddr     [6]byte
	addrType   uint8
	mtu        uint16
	streamID   string
	localOnPDU func([]byte)
	localReady chan *l2capSocket
}

// streamSocket holds the common connection/listener lifecycle, host gRPC
// bidirectional stream pump, epoll readiness, and SOL_BLUETOOTH options shared
// by L2CAP and RFCOMM sockets.
type streamSocket struct {
	baseSocket

	mu           sync.Mutex
	bound        bool
	listening    bool
	connected    bool
	connecting   bool
	closed       bool
	secLevel     uint8
	secKeySize   uint8
	deferSetup   bool
	streamCancel stdctx.CancelFunc
	streamTx     func([]byte) error
	streamMu     sync.Mutex
	listenCancel stdctx.CancelFunc
	acceptQueue  []pendingConn
	stateWaiters waiter.Queue
}

func (s *streamSocket) startHostListener(req *bluetoothpb.ListenRequest, defaultMTU uint16) (uint16, *syserr.Error) {
	lctx, lcancel := stdctx.WithCancel(s.stack.ctx)
	stream, err := s.stack.client.ListenStream(lctx, req)
	if err != nil {
		lcancel()
		return 0, syserr.ErrNotSupported
	}
	first, err := stream.Recv()
	if err != nil || first.GetReady() == nil {
		lcancel()
		return 0, syserr.ErrNotSupported
	}
	assignedPSM := uint16(first.GetReady().GetPsm())
	s.mu.Lock()
	s.listenCancel = lcancel
	s.mu.Unlock()

	go s.runHostListener(stream, defaultMTU)
	return assignedPSM, nil
}

func (s *streamSocket) runHostListener(stream bluetoothpb.BluetoothHost_ListenStreamClient, defaultMTU uint16) {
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
		mtu := uint16(inc.GetMtu())
		if mtu == 0 {
			mtu = defaultMTU
		}
		s.mu.Lock()
		if s.closed {
			s.mu.Unlock()
			return
		}
		s.acceptQueue = append(s.acceptQueue, pendingConn{
			bdaddr:   bd,
			addrType: addrTypeFromProto(inc.GetRemoteAddressType()),
			mtu:      mtu,
			streamID: inc.GetStreamId(),
		})
		s.mu.Unlock()
		s.stateWaiters.Notify(waiter.ReadableEvents)
	}
}

func (s *streamSocket) dequeuePending(t *kernel.Task, blocking bool) (pendingConn, *syserr.Error) {
	for {
		s.mu.Lock()
		if !s.listening {
			s.mu.Unlock()
			return pendingConn{}, syserr.ErrInvalidArgument
		}
		if len(s.acceptQueue) > 0 {
			item := s.acceptQueue[0]
			s.acceptQueue = s.acceptQueue[1:]
			s.mu.Unlock()
			return item, nil
		}
		s.mu.Unlock()
		if !blocking {
			return pendingConn{}, syserr.ErrWouldBlock
		}
		e, ch := waiter.NewChannelEntry(waiter.ReadableEvents | waiter.EventHUp)
		s.stateWaiters.EventRegister(&e)
		blockErr := t.Block(ch)
		s.stateWaiters.EventUnregister(&e)
		if blockErr != nil {
			return pendingConn{}, syserr.FromError(blockErr)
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

func (s *streamSocket) runConnect(blocking bool, fn func() *syserr.Error) *syserr.Error {
	finish := func() *syserr.Error {
		err := fn()
		s.mu.Lock()
		s.connecting = false
		if err == nil {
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

func (s *streamSocket) dialHostStream(open *bluetoothpb.StreamOpenHeader, defaultMTU uint16) (uint16, *syserr.Error) {
	sctx, scancel := stdctx.WithCancel(s.stack.ctx)
	stream, err := s.stack.client.OpenStream(sctx)
	if err != nil {
		scancel()
		return 0, syserr.ErrConnectionRefused
	}
	if err := stream.Send(&bluetoothpb.StreamChunk{
		Kind: &bluetoothpb.StreamChunk_Open{Open: open},
	}); err != nil {
		scancel()
		return 0, syserr.ErrConnectionRefused
	}
	return s.handshakeStream(scancel, stream, defaultMTU, syserr.ErrConnectionRefused)
}

func (s *streamSocket) acceptHostStream(streamID string, defaultMTU uint16) (uint16, *syserr.Error) {
	sctx, scancel := stdctx.WithCancel(s.stack.ctx)
	stream, err := s.stack.client.AcceptStream(sctx)
	if err != nil {
		scancel()
		return 0, syserr.ErrConnectionAborted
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
		return 0, syserr.ErrConnectionAborted
	}
	return s.handshakeStream(scancel, stream, defaultMTU, syserr.ErrConnectionAborted)
}

func (s *streamSocket) handshakeStream(scancel stdctx.CancelFunc, stream bidiChunkStream, defaultMTU uint16, failErr *syserr.Error) (uint16, *syserr.Error) {
	first, err := stream.Recv()
	if err != nil || first.GetReady() == nil {
		scancel()
		return 0, failErr
	}
	mtu := uint16(first.GetReady().GetMtu())
	if mtu == 0 {
		mtu = defaultMTU
	}
	s.attachStream(scancel, stream)
	return mtu, nil
}

func (s *streamSocket) attachStream(scancel stdctx.CancelFunc, stream bidiChunkStream) {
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

func (s *streamSocket) sendStreamPayload(payload []byte) (int, *syserr.Error) {
	s.mu.Lock()
	tx := s.streamTx
	s.mu.Unlock()
	if tx == nil {
		return 0, syserr.ErrNotConnected
	}
	if err := tx(payload); err != nil {
		return 0, syserr.ErrBrokenPipe
	}
	return len(payload), nil
}

func (s *streamSocket) Shutdown(t *kernel.Task, _ int) *syserr.Error {
	s.mu.Lock()
	cancel := s.streamCancel
	s.mu.Unlock()
	if cancel != nil {
		cancel()
	}
	s.closeKernelWrite(t)
	return nil
}

func (s *streamSocket) Readiness(mask waiter.EventMask) waiter.EventMask {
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

func (s *streamSocket) EventRegister(e *waiter.Entry) error {
	s.stateWaiters.EventRegister(e)
	return s.ep.EventRegister(e)
}

func (s *streamSocket) EventUnregister(e *waiter.Entry) {
	s.stateWaiters.EventUnregister(e)
	s.ep.EventUnregister(e)
}

func (s *streamSocket) consumeDeferZeroRead(dst usermem.IOSequence) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.deferSetup && dst.NumBytes() == 0 {
		s.deferSetup = false
		return true
	}
	return false
}

func (s *streamSocket) getCommonBTOptLocked(name int) (marshal.Marshallable, *syserr.Error) {
	switch name {
	case btOptSec:
		out := primitive.ByteSlice{s.secLevel, s.secKeySize}
		return &out, nil
	case btOptDefer:
		var v primitive.Int32
		if s.deferSetup {
			v = 1
		}
		return &v, nil
	default:
		return nil, syserr.ErrProtocolNotAvailable
	}
}

func (s *streamSocket) setCommonBTOptLocked(name int, opt []byte) *syserr.Error {
	switch name {
	case btOptSec:
		if len(opt) >= 1 {
			s.secLevel = opt[0]
		}
		if len(opt) >= 2 {
			s.secKeySize = opt[1]
		}
		return nil
	case btOptDefer:
		if len(opt) < sizeOfInt32 {
			return syserr.ErrInvalidArgument
		}
		s.deferSetup = binary.LittleEndian.Uint32(opt) != 0
		return nil
	default:
		return syserr.ErrProtocolNotAvailable
	}
}

func (s *streamSocket) finishRelease(ctx context.Context, listenCancel, streamCancel stdctx.CancelFunc, pending []pendingConn) {
	if listenCancel != nil {
		listenCancel()
	}
	if streamCancel != nil {
		streamCancel()
	}
	for _, p := range pending {
		if p.localReady != nil {
			close(p.localReady)
		}
	}
	if t := kernel.TaskFromContext(ctx); t != nil {
		t.Kernel().DeleteSocket(&s.vfsfd)
	}
	s.closeTransport(ctx)
}
