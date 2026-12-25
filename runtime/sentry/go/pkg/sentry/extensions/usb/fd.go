//go:build linux || android

package usb

import (
	stdctx "context"
	"io"
	"sync"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

type pendingURB struct {
	block        *urbBlock
	hostPtr      uintptr
	guestUrbAddr hostarch.Addr
	guestBufAddr hostarch.Addr
	urbType      uint8
	endpoint     uint8
	isIn         bool
	bufferLen    int
	isoLens      []uint32

	// Protected by fd.mu.
	discardInFlight int
	releaseWhenDone bool

	// Non-nil for internal synchronous CONTROL/BULK URBs.
	syncDone       chan struct{}
	syncDoneClosed bool
	syncAbandoned  bool
	syncStatus     int32
	syncActual     int32
	syncErr        error
}

type usbdevFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	hub       *Hub
	deviceID  uint32
	busNum    uint8
	isRootHub bool
	readOnly  bool

	hostFD        int
	hasLease      bool
	notifierAdded bool
	pool          *urbPool
	wq            waiter.Queue

	mu          sync.Mutex
	offset      int64
	inflight    map[uintptr]*pendingURB
	reapedAsync []*pendingURB
}

func (h *Hub) openRootHub(ctx context.Context, busNum uint8, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	if vfs.AccessTypesForOpenFlags(&opts)&vfs.MayWrite != 0 {
		return nil, linuxerr.EACCES
	}
	h.mu.RLock()
	_, ok := h.buses[busNum]
	h.mu.RUnlock()
	if !ok {
		return nil, linuxerr.ENODEV
	}
	fd := &usbdevFD{
		hub:       h,
		busNum:    busNum,
		isRootHub: true,
		readOnly:  true,
		hostFD:    -1,
	}
	if err := fd.file.Init(fd, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true,
		DenyPRead:         false,
		DenyPWrite:        true,
	}); err != nil {
		return nil, err
	}
	return &fd.file, nil
}

func (h *Hub) openDevice(ctx context.Context, deviceID uint32, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	rec, ok := h.getDevice(deviceID)
	if !ok {
		return nil, linuxerr.ENODEV
	}

	wantsWrite := vfs.AccessTypesForOpenFlags(&opts)&vfs.MayWrite != 0
	if !wantsWrite {
		fd := &usbdevFD{
			hub:      h,
			deviceID: deviceID,
			busNum:   rec.busNum,
			readOnly: true,
			hostFD:   -1,
		}
		if err := fd.file.Init(fd, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
			UseDentryMetadata: true,
			DenyPRead:         false,
			DenyPWrite:        true,
		}); err != nil {
			return nil, err
		}
		return &fd.file, nil
	}

	hostFD, err := h.openDeviceInterruptible(ctx, deviceID)
	if err != nil {
		return nil, err
	}

	fd := &usbdevFD{
		hub:      h,
		deviceID: deviceID,
		busNum:   rec.busNum,
		readOnly: false,
		hostFD:   hostFD,
		hasLease: true,
		pool:     newURBPool(maxInFlightBytesPerFD),
		inflight: make(map[uintptr]*pendingURB),
	}
	if err := fdnotifier.AddFD(int32(hostFD), &fd.wq); err != nil {
		_ = unix.Close(hostFD)
		h.releaseHostLease()
		return nil, err
	}
	fd.notifierAdded = true

	if err := fd.file.Init(fd, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true,
		DenyPRead:         false,
		DenyPWrite:        true,
	}); err != nil {
		fdnotifier.RemoveFD(int32(hostFD))
		_ = unix.Close(hostFD)
		h.releaseHostLease()
		return nil, err
	}
	return &fd.file, nil
}

// openHostDevice acquires an owned kernel usbdevfs FD from the in-process Host
// and enriches Hub metadata. Guarantees never returning both hostFD >= 0 and a
// non-nil error so lease ownership stays unambiguous.
func (h *Hub) openHostDevice(ctx stdctx.Context, deviceID uint32, requestPermission bool) (int, error) {
	if h.host == nil || h.closed.Load() {
		return -1, linuxerr.ENODEV
	}
	res, err := h.host.OpenDevice(ctx, deviceID, requestPermission)
	if err != nil {
		if h.closed.Load() {
			return -1, linuxerr.ENODEV
		}
		return -1, err
	}
	if res.FD < 0 {
		return -1, linuxerr.EIO
	}
	speed := probeFDSpeed(res.FD)
	if !h.enrichFromOpen(deviceID, res.RawDescriptors, res.Serial, speed) {
		_ = unix.Close(res.FD)
		h.releaseHostLease()
		return -1, linuxerr.ENODEV
	}
	return res.FD, nil
}

func (h *Hub) openDeviceInterruptible(ctx context.Context, deviceID uint32) (int, error) {
	openCtx, cancelOpen := stdctx.WithTimeout(h.ctx, usbOpenTimeout)
	type openOutcome struct {
		hostFD int
		err    error
	}
	resCh := make(chan openOutcome, 1)
	doneCh := make(chan struct{})
	go func() {
		defer cancelOpen()
		hostFD, err := h.openHostDevice(openCtx, deviceID, true)
		resCh <- openOutcome{hostFD: hostFD, err: err}
		close(doneCh)
	}()

	if t := kernel.TaskFromContext(ctx); t != nil {
		if err := t.Block(doneCh); err != nil {
			cancelOpen()
			go func() {
				res := <-resCh
				if res.err == nil && res.hostFD >= 0 {
					_ = unix.Close(res.hostFD)
					h.releaseHostLease()
				}
			}()
			return -1, linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	} else {
		<-doneCh
	}
	res := <-resCh
	return res.hostFD, res.err
}

func (fd *usbdevFD) descriptorBytes() ([]byte, error) {
	if fd.isRootHub {
		fd.hub.mu.RLock()
		bus, ok := fd.hub.buses[fd.busNum]
		superSpeed := ok && bus.superSpeed
		fd.hub.mu.RUnlock()
		if !ok {
			return nil, linuxerr.ENODEV
		}
		return rootHubDescriptors(fd.busNum, superSpeed), nil
	}
	rec, ok := fd.hub.getDevice(fd.deviceID)
	if !ok {
		return nil, linuxerr.ENODEV
	}
	return rec.rawDescriptors, nil
}

// Read implements vfs.FileDescriptionImpl.Read (matches Linux usbdev_read).
func (fd *usbdevFD) Read(ctx context.Context, dst usermem.IOSequence, _ vfs.ReadOptions) (int64, error) {
	data, err := fd.descriptorBytes()
	if err != nil {
		return 0, err
	}
	fd.mu.Lock()
	off := fd.offset
	fd.mu.Unlock()
	if off >= int64(len(data)) {
		return 0, io.EOF
	}
	n, err := dst.CopyOut(ctx, data[off:])
	if n > 0 {
		fd.mu.Lock()
		fd.offset += int64(n)
		fd.mu.Unlock()
	}
	return int64(n), err
}

// PRead implements vfs.FileDescriptionImpl.PRead.
func (fd *usbdevFD) PRead(ctx context.Context, dst usermem.IOSequence, offset int64, _ vfs.ReadOptions) (int64, error) {
	if offset < 0 {
		return 0, linuxerr.EINVAL
	}
	data, err := fd.descriptorBytes()
	if err != nil {
		return 0, err
	}
	if offset >= int64(len(data)) {
		return 0, io.EOF
	}
	n, err := dst.CopyOut(ctx, data[offset:])
	return int64(n), err
}

// Seek implements vfs.FileDescriptionImpl.Seek.
func (fd *usbdevFD) Seek(_ context.Context, offset int64, whence int32) (int64, error) {
	fd.mu.Lock()
	defer fd.mu.Unlock()
	var next int64
	switch whence {
	case io.SeekStart:
		next = offset
	case io.SeekCurrent:
		next = fd.offset + offset
	default:
		return 0, linuxerr.EINVAL
	}
	if next < 0 {
		return 0, linuxerr.EINVAL
	}
	fd.offset = next
	return next, nil
}

// ConfigureMMap implements vfs.FileDescriptionImpl.ConfigureMMap.
func (*usbdevFD) ConfigureMMap(context.Context, *memmap.MMapOpts) error {
	return linuxerr.ENODEV
}

// Epollable implements vfs.FileDescriptionImpl.Epollable.
func (*usbdevFD) Epollable() bool { return true }

// EventRegister implements waiter.Waitable.EventRegister.
func (fd *usbdevFD) EventRegister(e *waiter.Entry) error {
	fd.wq.EventRegister(e)
	if fd.notifierAdded {
		_ = fdnotifier.UpdateFD(int32(fd.hostFD))
	}
	if ready := fd.Readiness(e.Mask()); ready != 0 {
		fd.wq.Notify(ready)
	}
	return nil
}

// EventUnregister implements waiter.Waitable.EventUnregister.
func (fd *usbdevFD) EventUnregister(e *waiter.Entry) {
	fd.wq.EventUnregister(e)
	if fd.notifierAdded {
		_ = fdnotifier.UpdateFD(int32(fd.hostFD))
	}
}

// Readiness implements waiter.Waitable.Readiness (matches Linux usbdev_poll).
func (fd *usbdevFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	if fd.readOnly || fd.hostFD < 0 {
		if !fd.isRootHub {
			if _, ok := fd.hub.getDevice(fd.deviceID); !ok {
				return (waiter.EventErr | waiter.EventHUp) & mask
			}
		}
		return 0
	}
	var ready waiter.EventMask
	fd.mu.Lock()
	if len(fd.reapedAsync) > 0 {
		ready |= waiter.WritableEvents
	}
	fd.mu.Unlock()
	pollMask := mask & (waiter.WritableEvents | waiter.EventErr | waiter.EventHUp)
	if pollMask != 0 {
		ready |= fdnotifier.NonBlockingPoll(int32(fd.hostFD), pollMask)
	}
	return ready & mask
}

// Release implements vfs.FileDescriptionImpl.Release.
// Safety order: RemoveFD -> close(hostFD) (kernel usb_kill_urb synchronously)
// -> Munmap all remaining off-heap URB blocks -> release host FGS lease.
func (fd *usbdevFD) Release(context.Context) {
	if fd.notifierAdded {
		fdnotifier.RemoveFD(int32(fd.hostFD))
		fd.notifierAdded = false
	}
	if fd.hostFD >= 0 {
		_ = unix.Close(fd.hostFD)
		fd.hostFD = -1
	}
	fd.mu.Lock()
	inflight := fd.inflight
	fd.inflight = nil
	reaped := fd.reapedAsync
	fd.reapedAsync = nil
	fd.mu.Unlock()

	if fd.pool != nil {
		for _, u := range inflight {
			if u.block != nil {
				fd.pool.release(u.block)
				u.block = nil
			}
		}
		for _, u := range reaped {
			if u.block != nil {
				fd.pool.release(u.block)
				u.block = nil
			}
		}
		fd.pool.destroy()
	}
	if fd.hasLease {
		fd.hasLease = false
		fd.hub.releaseHostLease()
	}
}
