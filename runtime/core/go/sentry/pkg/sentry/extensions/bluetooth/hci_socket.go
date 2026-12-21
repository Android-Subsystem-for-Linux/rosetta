//go:build linux || android

package bluetooth

import (
	"bytes"
	stdctx "context"
	"encoding/binary"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/marshal"
	"gvisor.dev/gvisor/pkg/marshal/primitive"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	hciIoctlDevUp       = 0x400448c9
	hciIoctlDevDown     = 0x400448ca
	hciIoctlDevReset    = 0x400448cb
	hciIoctlGetDevList  = 0x800448d2
	hciIoctlGetDevInfo  = 0x800448d3
	hciIoctlGetConnList = 0x800448d4

	hciOptDataDir   = 1
	hciOptFilter    = 2
	hciOptTimeStamp = 3

	hciFlagUp       = 1 << 0
	hciFlagRunning  = 1 << 2
	hciBusVirtual   = 5
	hciDevInfoSize  = 92
	hciConnInfoSize = 16
	hciLinkACL      = 0x01
	hciLinkLE       = 0x80
)

type hciSocket struct {
	baseSocket

	mu      sync.Mutex
	bound   bool
	closed  bool
	devID   uint16
	channel uint16
	filter  []byte
	dataDir int32
	ts      int32
	host    *hostdev.SeqpacketClient
}

var _ socket.Socket = (*hciSocket)(nil)

func newHCISocket(t *kernel.Task, stack *Stack, stype linux.SockType) (*vfs.FileDescription, *syserr.Error) {
	s := &hciSocket{}
	if err := s.initConnectionless(t, stack, stype, linux.BTPROTO_HCI); err != nil {
		return nil, err
	}
	fd, err := s.initSockFD(t, s)
	if err != nil {
		s.closeTransport(t)
		return nil, err
	}
	return fd, nil
}

func (s *hciSocket) Release(ctx context.Context) {
	s.mu.Lock()
	s.closed = true
	host := s.host
	s.host = nil
	s.mu.Unlock()

	if host != nil {
		host.Close()
	}
	if t := kernel.TaskFromContext(ctx); t != nil {
		t.Kernel().DeleteSocket(&s.vfsfd)
	}
	s.closeTransport(ctx)
}

func (s *hciSocket) Bind(_ *kernel.Task, sockaddr []byte) *syserr.Error {
	sa, err := parseSockAddrHCI(sockaddr)
	if err != nil {
		return err
	}
	switch sa.Channel {
	case linux.HCI_CHANNEL_CONTROL, linux.HCI_CHANNEL_MONITOR, linux.HCI_CHANNEL_LOGGING:
		if sa.Dev != linux.HCI_DEV_NONE {
			return syserr.ErrInvalidArgument
		}
	case linux.HCI_CHANNEL_RAW, linux.HCI_CHANNEL_USER:
		if sa.Dev != 0 && sa.Dev != linux.HCI_DEV_NONE {
			return syserr.ErrNoDevice
		}
	default:
		return syserr.ErrInvalidArgument
	}

	s.mu.Lock()
	if s.bound {
		s.mu.Unlock()
		return syserr.ErrInvalidArgument
	}
	s.bound = true
	s.devID = sa.Dev
	s.channel = sa.Channel
	s.mu.Unlock()

	if sa.Channel == linux.HCI_CHANNEL_CONTROL {
		if _, err := s.ensureHostMgmt(); err != nil {
			s.mu.Lock()
			s.bound = false
			s.mu.Unlock()
			return err
		}
	}
	return nil
}

func (s *hciSocket) ensureHostMgmt() (*hostdev.SeqpacketClient, *syserr.Error) {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return nil, syserr.ErrBadFD
	}
	if s.host != nil && !s.host.Closed() {
		h := s.host
		s.mu.Unlock()
		return h, nil
	}
	stale := s.host
	s.host = nil
	s.mu.Unlock()
	if stale != nil {
		stale.Close()
	}

	ctx, cancel := stdctx.WithTimeout(s.stack.ctx, defaultRPCBudget)
	defer cancel()
	fd, serr := s.stack.openMgmt(ctx)
	if serr != nil {
		return nil, serr
	}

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
	})

	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		client.Close()
		return nil, syserr.ErrBadFD
	}
	if s.host != nil && !s.host.Closed() {
		existing := s.host
		s.mu.Unlock()
		client.Close()
		return existing, nil
	}
	s.host = client
	s.mu.Unlock()
	return client, nil
}

func (*hciSocket) Connect(*kernel.Task, []byte, bool) *syserr.Error {
	return syserr.ErrNotSupported
}

func (*hciSocket) Listen(*kernel.Task, int) *syserr.Error {
	return syserr.ErrNotSupported
}

func (*hciSocket) Accept(*kernel.Task, bool, int, bool) (int32, linux.SockAddr, uint32, *syserr.Error) {
	return 0, nil, 0, syserr.ErrNotSupported
}

func (*hciSocket) Shutdown(*kernel.Task, int) *syserr.Error {
	return nil
}

func (s *hciSocket) GetSockName(*kernel.Task) (linux.SockAddr, uint32, *syserr.Error) {
	s.mu.Lock()
	sa := &linux.SockAddrHCI{
		Family:  linux.AF_BLUETOOTH,
		Dev:     s.devID,
		Channel: s.channel,
	}
	s.mu.Unlock()
	return sa, linux.SockAddrHCISize, nil
}

func (*hciSocket) GetPeerName(*kernel.Task) (linux.SockAddr, uint32, *syserr.Error) {
	return nil, 0, syserr.ErrNotConnected
}

func (s *hciSocket) GetSockOpt(_ *kernel.Task, level, name int, _ hostarch.Addr, _ int) (marshal.Marshallable, *syserr.Error) {
	if level == linux.SOL_SOCKET {
		return s.getCommonSockOpt(name)
	}
	if level == linux.SOL_HCI {
		s.mu.Lock()
		defer s.mu.Unlock()
		switch name {
		case hciOptDataDir:
			v := primitive.Int32(s.dataDir)
			return &v, nil
		case hciOptTimeStamp:
			v := primitive.Int32(s.ts)
			return &v, nil
		case hciOptFilter:
			out := make(primitive.ByteSlice, len(s.filter))
			copy(out, s.filter)
			return &out, nil
		}
	}
	return nil, syserr.ErrProtocolNotAvailable
}

func (s *hciSocket) SetSockOpt(_ *kernel.Task, level, name int, opt []byte) *syserr.Error {
	if level == linux.SOL_SOCKET {
		return s.setCommonSockOpt(name, opt)
	}
	if level == linux.SOL_HCI {
		s.mu.Lock()
		defer s.mu.Unlock()
		switch name {
		case hciOptDataDir:
			if len(opt) < sizeOfInt32 {
				return syserr.ErrInvalidArgument
			}
			s.dataDir = int32(binary.LittleEndian.Uint32(opt))
			return nil
		case hciOptTimeStamp:
			if len(opt) < sizeOfInt32 {
				return syserr.ErrInvalidArgument
			}
			s.ts = int32(binary.LittleEndian.Uint32(opt))
			return nil
		case hciOptFilter:
			s.filter = bytes.Clone(opt)
			return nil
		}
	}
	return syserr.ErrProtocolNotAvailable
}

func (s *hciSocket) Write(ctx context.Context, src usermem.IOSequence, opts vfs.WriteOptions) (int64, error) {
	if opts.Flags != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	n, err := s.sendPayload(ctx, src)
	return int64(n), err.ToError()
}

func (s *hciSocket) SendMsg(t *kernel.Task, src usermem.IOSequence, _ []byte, _ int, _ bool, _ ktime.Time, _ socket.ControlMessages) (int, *syserr.Error) {
	return s.sendPayload(t, src)
}

func (s *hciSocket) sendPayload(ctx context.Context, src usermem.IOSequence) (int, *syserr.Error) {
	s.mu.Lock()
	bound := s.bound
	channel := s.channel
	s.mu.Unlock()

	if !bound {
		return 0, syserr.ErrBadFD
	}
	switch channel {
	case linux.HCI_CHANNEL_CONTROL:
		payload, err := copyInPayload(ctx, src, btMaxPacketSize)
		if err != nil {
			return 0, err
		}
		host, err := s.ensureHostMgmt()
		if err != nil {
			return 0, err
		}
		if sendErr := host.Send(payload); sendErr != nil {
			host.Close()
			host, err = s.ensureHostMgmt()
			if err != nil {
				return 0, err
			}
			if sendErr = host.Send(payload); sendErr != nil {
				return 0, syserr.ErrBrokenPipe
			}
		}
		return len(payload), nil
	case linux.HCI_CHANNEL_RAW, linux.HCI_CHANNEL_USER:
		// Public Android SDK does not expose raw HCI commands or user-channel access.
		return 0, syserr.ErrNotSupported
	default:
		return 0, syserr.ErrInvalidArgument
	}
}

func (s *hciSocket) RecvMsg(t *kernel.Task, dst usermem.IOSequence, flags int, haveDeadline bool, deadline ktime.Time, _ bool, _ uint64) (int, int, linux.SockAddr, uint32, socket.ControlMessages, *syserr.Error) {
	s.mu.Lock()
	from := &linux.SockAddrHCI{
		Family:  linux.AF_BLUETOOTH,
		Dev:     s.devID,
		Channel: s.channel,
	}
	s.mu.Unlock()
	return s.recvFromEndpoint(t, dst, flags, haveDeadline, deadline, from)
}

func (s *hciSocket) Ioctl(ctx context.Context, uio usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	cmd := args[1].Uint()
	arg := args[2].Pointer()
	switch cmd {
	case hciIoctlGetDevList:
		return 0, s.ioctlGetDevList(ctx, uio, arg)
	case hciIoctlGetDevInfo:
		return 0, s.ioctlGetDevInfo(ctx, uio, arg)
	case hciIoctlGetConnList:
		return 0, s.ioctlGetConnList(ctx, uio, arg)
	case hciIoctlDevUp:
		return 0, s.stack.hciDevCtl(btHciCtlUp)
	case hciIoctlDevDown:
		return 0, s.stack.hciDevCtl(btHciCtlDown)
	case hciIoctlDevReset:
		return 0, s.stack.hciDevCtl(btHciCtlReset)
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (s *hciSocket) ioctlGetDevList(ctx context.Context, uio usermem.IO, ptr hostarch.Addr) error {
	var hdr [4]byte
	if _, err := uio.CopyIn(ctx, ptr, hdr[:], usermem.IOOpts{}); err != nil {
		return err
	}
	if binary.LittleEndian.Uint16(hdr[0:2]) == 0 {
		return linuxerr.EINVAL
	}
	snap := s.stack.refreshAdapter()
	var opt uint32
	if snap.poweredAndPermitted() {
		opt = hciFlagUp | hciFlagRunning
	}
	var resp [12]byte
	binary.LittleEndian.PutUint16(resp[0:2], 1)
	binary.LittleEndian.PutUint16(resp[4:6], 0)
	binary.LittleEndian.PutUint32(resp[8:12], opt)
	_, err := uio.CopyOut(ctx, ptr, resp[:], usermem.IOOpts{})
	return err
}

func (s *hciSocket) ioctlGetDevInfo(ctx context.Context, uio usermem.IO, ptr hostarch.Addr) error {
	var idBuf [2]byte
	if _, err := uio.CopyIn(ctx, ptr, idBuf[:], usermem.IOOpts{}); err != nil {
		return err
	}
	if binary.LittleEndian.Uint16(idBuf[:]) != 0 {
		return linuxerr.ENODEV
	}
	snap := s.stack.refreshAdapter()
	addr := s.stack.controllerBDAddr()

	var di [hciDevInfoSize]byte
	binary.LittleEndian.PutUint16(di[0:2], 0)
	copy(di[2:10], "hci0")
	copy(di[10:16], addr[:])
	if snap.poweredAndPermitted() {
		binary.LittleEndian.PutUint32(di[16:20], hciFlagUp|hciFlagRunning)
	}
	di[20] = hciBusVirtual
	// Report LE Supported + BR/EDR Supported feature bits so hciconfig displays dual-mode.
	di[21+4] = 0x60
	binary.LittleEndian.PutUint16(di[44:46], 1021)
	binary.LittleEndian.PutUint16(di[46:48], 8)
	binary.LittleEndian.PutUint16(di[48:50], 64)
	binary.LittleEndian.PutUint16(di[50:52], 8)
	_, err := uio.CopyOut(ctx, ptr, di[:], usermem.IOOpts{})
	return err
}

func (s *hciSocket) ioctlGetConnList(ctx context.Context, uio usermem.IO, ptr hostarch.Addr) error {
	var hdr [4]byte
	if _, err := uio.CopyIn(ctx, ptr, hdr[:], usermem.IOOpts{}); err != nil {
		return err
	}
	if binary.LittleEndian.Uint16(hdr[0:2]) != 0 {
		return linuxerr.ENODEV
	}
	maxNum := int(binary.LittleEndian.Uint16(hdr[2:4]))
	conns := s.stack.getConnList()
	if len(conns) > maxNum {
		conns = conns[:maxNum]
	}
	out := make([]byte, 4+len(conns)*hciConnInfoSize)
	binary.LittleEndian.PutUint16(out[0:2], 0)
	binary.LittleEndian.PutUint16(out[2:4], uint16(len(conns)))
	for i, c := range conns {
		off := 4 + i*hciConnInfoSize
		binary.LittleEndian.PutUint16(out[off:off+2], uint16(i+1))
		copy(out[off+2:off+8], c.bdaddr[:])
		if c.linkType != 0 {
			out[off+8] = hciLinkLE
		} else {
			out[off+8] = hciLinkACL
		}
		out[off+9] = 1
		binary.LittleEndian.PutUint16(out[off+10:off+12], 1)
	}
	_, err := uio.CopyOut(ctx, ptr, out, usermem.IOOpts{})
	return err
}
