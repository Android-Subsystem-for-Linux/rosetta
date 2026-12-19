//go:build linux || android

package bluetooth

import (
	"errors"
	"sync"
	"time"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/marshal"
	"gvisor.dev/gvisor/pkg/marshal/primitive"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sockfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	sizeOfInt32   = 4
	defaultBufLen = 64 << 10
)

// baseSocket embeds gVisor's VFS and unix/transport endpoint plumbing so HCI,
// L2CAP, and RFCOMM sockets share blocking/timeout reads, MSG_PEEK/MSG_TRUNC,
// epoll readiness, and standard SOL_SOCKET options without custom ring buffers.
type baseSocket struct {
	vfsfd vfs.FileDescription
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.LockFD
	socket.SendReceiveTimeout

	stack    *Stack
	stype    linux.SockType
	protocol int

	epMu        sync.Mutex
	ep          transport.Endpoint
	kernelPeer  transport.Endpoint // paired end for stream/seqpacket sockets
	dgramSender transport.Sender   // unidirectional sender for connectionless sockets
	recvBufSize uint32
	sendBufSize uint32
	lastErr     int32
}

func (b *baseSocket) initConnectionless(ctx context.Context, stack *Stack, stype linux.SockType, protocol int) *syserr.Error {
	ep := transport.NewConnectionless(ctx)
	if err := ep.Bind(transport.Address{Addr: "bt"}); err != nil {
		ep.Close(ctx)
		return err
	}
	sender, err := ep.(transport.BoundEndpoint).UnidirectionalConnect(ctx)
	if err != nil {
		ep.Close(ctx)
		return err
	}
	b.stack = stack
	b.stype = stype
	b.protocol = protocol
	b.ep = ep
	b.dgramSender = sender
	b.recvBufSize = defaultBufLen
	b.sendBufSize = defaultBufLen
	b.Init(&vfs.FileLocks{})
	return nil
}

func (b *baseSocket) initPaired(t *kernel.Task, stack *Stack, stype linux.SockType, protocol int) {
	epStype := stype
	if epStype != linux.SOCK_STREAM && epStype != linux.SOCK_SEQPACKET {
		epStype = linux.SOCK_SEQPACKET
	}
	guestEnd, kernelEnd := transport.NewPair(t, epStype, t.Kernel())
	b.stack = stack
	b.stype = stype
	b.protocol = protocol
	b.ep = guestEnd
	b.kernelPeer = kernelEnd
	b.recvBufSize = defaultBufLen
	b.sendBufSize = defaultBufLen
	b.Init(&vfs.FileLocks{})
}

func (b *baseSocket) initSockFD(t *kernel.Task, impl vfs.FileDescriptionImpl) (*vfs.FileDescription, *syserr.Error) {
	mnt := t.Kernel().SocketMount()
	d := sockfs.NewDentry(t, mnt)
	defer d.DecRef(t)
	if err := b.vfsfd.Init(impl, linux.O_RDWR, t.Credentials(), mnt, d, &vfs.FileDescriptionOptions{
		DenyPRead:         true,
		DenyPWrite:        true,
		UseDentryMetadata: true,
		SpecialFile:       true,
	}); err != nil {
		return nil, syserr.FromError(err)
	}
	return &b.vfsfd, nil
}

func (b *baseSocket) closeTransport(ctx context.Context) {
	b.epMu.Lock()
	sender := b.dgramSender
	b.dgramSender = nil
	peer := b.kernelPeer
	b.kernelPeer = nil
	ep := b.ep
	b.epMu.Unlock()

	if sender != nil {
		sender.Release(ctx)
	}
	if peer != nil {
		peer.Close(ctx)
	}
	if ep != nil {
		ep.Close(ctx)
	}
}

// enqueuePacket delivers a single frame to the guest receive queue.
func (b *baseSocket) enqueuePacket(ctx context.Context, data []byte) bool {
	b.epMu.Lock()
	sender := b.dgramSender
	peer := b.kernelPeer
	b.epMu.Unlock()

	if sender != nil {
		_, notify, err := sender.Send(ctx, [][]byte{data}, transport.ControlMessages{}, transport.Address{})
		if err != nil {
			return false
		}
		if notify {
			sender.NotifyDataReady()
		}
		return true
	}
	if peer != nil {
		_, notify, err := peer.SendMsg(ctx, [][]byte{data}, transport.ControlMessages{}, nil)
		if err != nil {
			return false
		}
		if notify != nil {
			notify()
		}
		return true
	}
	return false
}

// closeKernelWrite signals EOF / hangup to the guest reader.
func (b *baseSocket) closeKernelWrite(ctx context.Context) {
	b.epMu.Lock()
	peer := b.kernelPeer
	b.kernelPeer = nil
	b.epMu.Unlock()
	if peer != nil {
		peer.Close(ctx)
	}
}

func (*baseSocket) Epollable() bool { return true }

func (*baseSocket) PRead(context.Context, usermem.IOSequence, int64, vfs.ReadOptions) (int64, error) {
	return 0, linuxerr.ESPIPE
}

func (*baseSocket) PWrite(context.Context, usermem.IOSequence, int64, vfs.WriteOptions) (int64, error) {
	return 0, linuxerr.ESPIPE
}

func (*baseSocket) Ioctl(context.Context, usermem.IO, uintptr, arch.SyscallArguments) (uintptr, error) {
	return 0, linuxerr.ENOTTY
}

func (b *baseSocket) Read(ctx context.Context, dst usermem.IOSequence, opts vfs.ReadOptions) (int64, error) {
	if opts.Flags != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	if dst.NumBytes() == 0 {
		return 0, nil
	}
	r := unix.EndpointReader{
		Ctx:      ctx,
		Endpoint: b.ep,
	}
	n, err := dst.CopyOutFrom(ctx, &r)
	if r.Notify != nil {
		r.Notify()
	}
	return n, err
}

func (b *baseSocket) recvFromEndpoint(
	t *kernel.Task,
	dst usermem.IOSequence,
	flags int,
	haveDeadline bool,
	deadline ktime.Time,
	from linux.SockAddr,
) (int, int, linux.SockAddr, uint32, socket.ControlMessages, *syserr.Error) {
	var fromLen uint32
	if from != nil {
		fromLen = uint32(from.SizeBytes())
	}
	trunc := flags&linux.MSG_TRUNC != 0
	r := unix.EndpointReader{
		Ctx:      t,
		Endpoint: b.ep,
		Peek:     flags&linux.MSG_PEEK != 0,
	}
	doRead := func() (int64, error) {
		if trunc && dst.Addrs.NumBytes() == 0 {
			return 0, r.Truncate()
		}
		return dst.CopyOutFrom(t, &r)
	}
	n, err := doRead()
	if errors.Is(err, linuxerr.ErrWouldBlock) && flags&linux.MSG_DONTWAIT == 0 {
		e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
		if regErr := b.ep.EventRegister(&e); regErr != nil {
			return 0, 0, nil, 0, socket.ControlMessages{}, syserr.FromError(regErr)
		}
		defer b.ep.EventUnregister(&e)
		for errors.Is(err, linuxerr.ErrWouldBlock) {
			if blockErr := t.BlockWithDeadline(ch, haveDeadline, deadline); blockErr != nil {
				if linuxerr.Equals(linuxerr.ETIMEDOUT, blockErr) {
					return 0, 0, nil, 0, socket.ControlMessages{}, syserr.ErrTryAgain
				}
				return 0, 0, nil, 0, socket.ControlMessages{}, syserr.FromError(blockErr)
			}
			n, err = doRead()
		}
	}
	if r.Notify != nil {
		r.Notify()
	}
	if err != nil {
		return 0, 0, nil, 0, socket.ControlMessages{}, syserr.FromError(err)
	}
	var mflags int
	if n < r.MsgSize {
		mflags |= linux.MSG_TRUNC
	}
	if trunc {
		n = r.MsgSize
	}
	return int(n), mflags, from, fromLen, socket.ControlMessages{}, nil
}

func (b *baseSocket) Readiness(mask waiter.EventMask) waiter.EventMask {
	ready := b.ep.Readiness(mask)
	if mask&waiter.WritableEvents != 0 {
		ready |= waiter.WritableEvents
	}
	return ready & mask
}

func (b *baseSocket) EventRegister(e *waiter.Entry) error {
	return b.ep.EventRegister(e)
}

func (b *baseSocket) EventUnregister(e *waiter.Entry) {
	b.ep.EventUnregister(e)
}

func (*baseSocket) GetPeerCreds(*kernel.Task) (marshal.Marshallable, *syserr.Error) {
	return nil, syserr.ErrNotSupported
}

func (*baseSocket) State() uint32 { return 0 }

func (b *baseSocket) Type() (int, linux.SockType, int) {
	return linux.AF_BLUETOOTH, b.stype, b.protocol
}

func (b *baseSocket) getCommonSockOpt(name int) (marshal.Marshallable, *syserr.Error) {
	switch name {
	case linux.SO_TYPE:
		v := primitive.Int32(b.stype)
		return &v, nil
	case linux.SO_DOMAIN:
		v := primitive.Int32(linux.AF_BLUETOOTH)
		return &v, nil
	case linux.SO_PROTOCOL:
		v := primitive.Int32(b.protocol)
		return &v, nil
	case linux.SO_ERROR:
		b.epMu.Lock()
		code := b.lastErr
		b.lastErr = 0
		b.epMu.Unlock()
		v := primitive.Int32(code)
		return &v, nil
	case linux.SO_RCVBUF:
		b.epMu.Lock()
		v := primitive.Int32(b.recvBufSize)
		b.epMu.Unlock()
		return &v, nil
	case linux.SO_SNDBUF:
		b.epMu.Lock()
		v := primitive.Int32(b.sendBufSize)
		b.epMu.Unlock()
		return &v, nil
	case linux.SO_SNDTIMEO:
		tv := linux.NsecToTimeval(b.SendTimeout())
		return &tv, nil
	case linux.SO_RCVTIMEO:
		tv := linux.NsecToTimeval(b.RecvTimeout())
		return &tv, nil
	case linux.SO_LINGER:
		var linger linux.Linger
		return &linger, nil
	case linux.SO_PASSCRED:
		var v primitive.Int32
		if b.ep.SocketOptions().GetPassCred() {
			v = 1
		}
		return &v, nil
	default:
		return nil, syserr.ErrProtocolNotAvailable
	}
}

func (b *baseSocket) setCommonSockOpt(name int, opt []byte) *syserr.Error {
	switch name {
	case linux.SO_RCVBUF, linux.SO_RCVBUFFORCE:
		if len(opt) < sizeOfInt32 {
			return syserr.ErrInvalidArgument
		}
		b.epMu.Lock()
		b.recvBufSize = hostarch.ByteOrder.Uint32(opt)
		b.epMu.Unlock()
		return nil
	case linux.SO_SNDBUF, linux.SO_SNDBUFFORCE:
		if len(opt) < sizeOfInt32 {
			return syserr.ErrInvalidArgument
		}
		b.epMu.Lock()
		b.sendBufSize = hostarch.ByteOrder.Uint32(opt)
		b.epMu.Unlock()
		return nil
	case linux.SO_PASSCRED:
		if len(opt) < sizeOfInt32 {
			return syserr.ErrInvalidArgument
		}
		b.ep.SocketOptions().SetPassCred(hostarch.ByteOrder.Uint32(opt) != 0)
		return nil
	case linux.SO_SNDTIMEO:
		return setTimeoutOpt(opt, b.SetSendTimeout)
	case linux.SO_RCVTIMEO:
		return setTimeoutOpt(opt, b.SetRecvTimeout)
	case linux.SO_LINGER, linux.SO_REUSEADDR, linux.SO_KEEPALIVE, linux.SO_TIMESTAMP:
		return nil
	default:
		return syserr.ErrProtocolNotAvailable
	}
}

func setTimeoutOpt(opt []byte, apply func(int64)) *syserr.Error {
	if len(opt) < linux.SizeOfTimeval {
		return syserr.ErrInvalidArgument
	}
	var tv linux.Timeval
	tv.UnmarshalBytes(opt)
	if tv.Usec < 0 || tv.Usec >= int64(time.Second/time.Microsecond) {
		return syserr.ErrDomain
	}
	apply(tv.ToNsecCapped())
	return nil
}

func (b *baseSocket) setLastError(errno int32) {
	b.epMu.Lock()
	b.lastErr = errno
	b.epMu.Unlock()
}

func copyInPayload(ctx context.Context, src usermem.IOSequence, maxBytes int64) ([]byte, *syserr.Error) {
	n := src.NumBytes()
	if n < 0 || n > maxBytes {
		return nil, syserr.ErrMessageTooLong
	}
	buf := make([]byte, n)
	if n > 0 {
		if _, err := src.CopyIn(ctx, buf); err != nil {
			return nil, syserr.FromError(err)
		}
	}
	return buf, nil
}
