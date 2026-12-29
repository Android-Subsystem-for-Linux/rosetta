//go:build linux || android

package vinput

import (
	"bytes"
	"encoding/binary"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

// +stateify savable
type evdevDevice struct {
	hub  *Hub       `state:"nosave"`
	spec deviceSpec `state:"nosave"`

	mu       sync.Mutex              `state:"nosave"`
	clients  map[*evdevFD]struct{}   `state:"nosave"`
	grabber  *evdevFD                `state:"nosave"`
	keyState []byte                  `state:"nosave"`
	absState map[uint16]absInfo      `state:"nosave"`
	curSlot  int                     `state:"nosave"`
	mtSlots  [mtMaxSlots]mtSlotState `state:"nosave"`
}

type mtSlotState struct {
	trackingID int32
	posX       int32
	posY       int32
	toolType   int32
}

var _ vfs.Device = (*evdevDevice)(nil)

func newEvdevDevice(hub *Hub, spec deviceSpec) *evdevDevice {
	d := &evdevDevice{
		hub:      hub,
		spec:     spec,
		clients:  make(map[*evdevFD]struct{}),
		keyState: make([]byte, (keyMax+8)/8),
		absState: make(map[uint16]absInfo, len(spec.absAxes)),
	}
	for k, v := range spec.absAxes {
		d.absState[k] = v
	}
	for i := range d.mtSlots {
		d.mtSlots[i].trackingID = -1
	}
	return d
}

func (d *evdevDevice) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	fd := &evdevFD{
		dev:     d,
		clockID: linux.CLOCK_REALTIME,
	}
	if err := fd.file.Init(fd, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		return nil, err
	}
	d.mu.Lock()
	d.clients[fd] = struct{}{}
	d.mu.Unlock()
	return &fd.file, nil
}

func (d *evdevDevice) inject(events []rawInputEvent) {
	if len(events) == 0 {
		return
	}
	var hostTS unix.Timespec
	_ = unix.ClockGettime(unix.CLOCK_MONOTONIC, &hostTS)
	hostMonoUs := hostTS.Sec*1_000_000 + hostTS.Nsec/1_000

	var guestMonoUs, guestRealUs int64
	if d.hub.monoClock != nil {
		guestMonoUs = max(int64(0), d.hub.monoClock.Now().Nanoseconds()) / 1_000
	} else {
		guestMonoUs = hostMonoUs
	}
	if d.hub.realClock != nil {
		guestRealUs = max(int64(0), d.hub.realClock.Now().Nanoseconds()) / 1_000
	} else {
		guestRealUs = time.Now().UnixMicro()
	}

	d.mu.Lock()
	for i := range events {
		ev := &events[i]
		switch ev.etype {
		case evKey:
			if int(ev.code) <= keyMax {
				if ev.value != 0 {
					d.keyState[ev.code/8] |= 1 << (uint(ev.code) % 8)
				} else {
					d.keyState[ev.code/8] &^= 1 << (uint(ev.code) % 8)
				}
			}
		case evAbs:
			if info, ok := d.absState[ev.code]; ok {
				info.value = ev.value
				d.absState[ev.code] = info
			}
			switch ev.code {
			case absMTSlot:
				if ev.value >= 0 && ev.value < mtMaxSlots {
					d.curSlot = int(ev.value)
				}
			case absMTTrackingID:
				d.mtSlots[d.curSlot].trackingID = ev.value
			case absMTPositionX:
				d.mtSlots[d.curSlot].posX = ev.value
			case absMTPositionY:
				d.mtSlots[d.curSlot].posY = ev.value
			case absMTToolType:
				d.mtSlots[d.curSlot].toolType = ev.value
			}
		}
	}
	targets := make([]*evdevFD, 0, len(d.clients))
	if d.grabber != nil {
		targets = append(targets, d.grabber)
	} else {
		for c := range d.clients {
			targets = append(targets, c)
		}
	}
	d.mu.Unlock()

	for _, c := range targets {
		c.enqueue(events, hostMonoUs, guestMonoUs, guestRealUs)
	}
}

// +stateify savable
type evdevFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev *evdevDevice `state:"nosave"`

	readMu  sync.Mutex                  `state:"nosave"`
	mu      sync.Mutex                  `state:"nosave"`
	clockID int32                       `state:"nosave"`
	lastUs  int64                       `state:"nosave"`
	ring    [ringCapacity]rawInputEvent `state:"nosave"`
	head    int                         `state:"nosave"`
	headSeq uint64                      `state:"nosave"`
	count   int                         `state:"nosave"`
	wq      waiter.Queue                `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*evdevFD)(nil)

func (c *evdevFD) Release(context.Context) {
	c.dev.mu.Lock()
	delete(c.dev.clients, c)
	if c.dev.grabber == c {
		c.dev.grabber = nil
	}
	c.dev.mu.Unlock()
}

func (c *evdevFD) enqueue(events []rawInputEvent, hostMonoUs, guestMonoUs, guestRealUs int64) {
	c.mu.Lock()
	guestNowUs := guestRealUs
	if c.clockID == linux.CLOCK_MONOTONIC || c.clockID == linux.CLOCK_BOOTTIME {
		guestNowUs = guestMonoUs
	}
	for _, ev := range events {
		ev.sec, ev.usec, c.lastUs = translateEventTime(ev.sec, ev.usec, hostMonoUs, guestNowUs, c.lastUs)
		if c.count == ringCapacity {
			// Match Linux evdev overflow semantics: drop unread events, inject
			// EV_SYN/SYN_DROPPED, and keep the newest event so readers resync.
			c.head = 0
			c.headSeq += uint64(c.count)
			c.ring[0] = rawInputEvent{
				sec:   ev.sec,
				usec:  ev.usec,
				etype: evSyn,
				code:  synDropped,
				value: 0,
			}
			c.ring[1] = ev
			c.count = 2
			continue
		}
		tail := (c.head + c.count) % ringCapacity
		c.ring[tail] = ev
		c.count++
	}
	c.mu.Unlock()
	c.wq.Notify(waiter.ReadableEvents)
}

func (*evdevFD) Epollable() bool { return true }

func (c *evdevFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	c.mu.Lock()
	n := c.count
	c.mu.Unlock()
	if n > 0 {
		return waiter.ReadableEvents & mask
	}
	return 0
}

func (c *evdevFD) EventRegister(e *waiter.Entry) error {
	c.wq.EventRegister(e)
	if c.Readiness(waiter.ReadableEvents) != 0 {
		c.wq.Notify(waiter.ReadableEvents)
	}
	return nil
}

func (c *evdevFD) EventUnregister(e *waiter.Entry) {
	c.wq.EventUnregister(e)
}

func (c *evdevFD) Read(ctx context.Context, dst usermem.IOSequence, _ vfs.ReadOptions) (int64, error) {
	maxEvents := int(dst.NumBytes()) / sizeInputEvent
	if maxEvents <= 0 {
		return 0, linuxerr.EINVAL
	}
	c.readMu.Lock()
	defer c.readMu.Unlock()

	c.mu.Lock()
	if c.count == 0 {
		c.mu.Unlock()
		return 0, linuxerr.ErrWouldBlock
	}
	take := min(maxEvents, c.count)
	startSeq := c.headSeq
	buf := make([]byte, take*sizeInputEvent)
	for i := range take {
		ev := c.ring[(c.head+i)%ringCapacity]
		off := i * sizeInputEvent
		binary.LittleEndian.PutUint64(buf[off:off+8], uint64(ev.sec))
		binary.LittleEndian.PutUint64(buf[off+8:off+16], uint64(ev.usec))
		binary.LittleEndian.PutUint16(buf[off+16:off+18], ev.etype)
		binary.LittleEndian.PutUint16(buf[off+18:off+20], ev.code)
		binary.LittleEndian.PutUint32(buf[off+20:off+24], uint32(ev.value))
	}
	c.mu.Unlock()

	n, err := dst.CopyOut(ctx, buf)
	if copiedEvents := n / sizeInputEvent; copiedEvents > 0 {
		endSeq := startSeq + uint64(copiedEvents)
		c.mu.Lock()
		if c.headSeq < endSeq {
			advance := min(int(endSeq-c.headSeq), c.count)
			c.head = (c.head + advance) % ringCapacity
			c.headSeq += uint64(advance)
			c.count -= advance
		}
		c.mu.Unlock()
	}
	return int64(n), err
}

func (*evdevFD) Write(_ context.Context, src usermem.IOSequence, _ vfs.WriteOptions) (int64, error) {
	// Accept LED/SND writes cleanly as no-ops (libinput/compositors occasionally toggle keyboard LEDs).
	return src.NumBytes(), nil
}

func (c *evdevFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	cmd := args[1].Uint()
	if (cmd>>linux.IOC_TYPESHIFT)&((1<<linux.IOC_TYPEBITS)-1) != evIocType {
		return 0, linuxerr.ENOTTY
	}
	nr := linux.IOC_NR(cmd)
	size := int(linux.IOC_SIZE(cmd))
	addr := args[2].Pointer()

	switch {
	case nr == evNRVersion:
		var buf [4]byte
		binary.LittleEndian.PutUint32(buf[:], evVersion)
		return 0, hostdev.CopyOutStruct(ctx, io, addr, buf[:], size)
	case nr == evNRID:
		var buf [8]byte
		binary.LittleEndian.PutUint16(buf[0:2], busVirt)
		binary.LittleEndian.PutUint16(buf[2:4], vendorID)
		binary.LittleEndian.PutUint16(buf[4:6], c.dev.spec.product)
		binary.LittleEndian.PutUint16(buf[6:8], 1)
		return 0, hostdev.CopyOutStruct(ctx, io, addr, buf[:], size)
	case nr == evNRName:
		return copyOutCString(ctx, io, addr, size, c.dev.spec.name)
	case nr == evNRPhys:
		return copyOutCString(ctx, io, addr, size, c.dev.spec.phys)
	case nr == evNRUniq:
		return copyOutCString(ctx, io, addr, size, "")
	case nr == evNRProp:
		return copyOutBitmap(ctx, io, addr, size, c.dev.spec.propBit)
	case nr == evNRMTSlots:
		return 0, c.ioctlMTSlots(ctx, io, addr, size)
	case nr == evNRKey:
		c.dev.mu.Lock()
		snap := bytes.Clone(c.dev.keyState)
		c.dev.mu.Unlock()
		return copyOutBitmap(ctx, io, addr, size, snap)
	case nr == evNRLed, nr == evNRSnd, nr == evNRSw:
		return copyOutBitmap(ctx, io, addr, size, nil)
	case nr >= evNRBitBase && nr <= evNRBitEnd:
		return c.ioctlGetBit(ctx, io, addr, size, nr-evNRBitBase)
	case nr >= evNRAbsBase && nr <= evNRAbsEnd:
		return 0, c.ioctlGetAbs(ctx, io, addr, size, uint16(nr-evNRAbsBase))
	case nr == evNRGrab:
		return 0, c.ioctlGrab(args[2].Int())
	case nr == evNRSClockID:
		var buf [4]byte
		if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], 4); err != nil {
			return 0, err
		}
		cid := int32(binary.LittleEndian.Uint32(buf[:]))
		if cid != linux.CLOCK_REALTIME && cid != linux.CLOCK_MONOTONIC && cid != linux.CLOCK_BOOTTIME {
			return 0, linuxerr.EINVAL
		}
		c.mu.Lock()
		if c.clockID != cid {
			c.clockID = cid
			c.lastUs = 0
		}
		c.mu.Unlock()
		return 0, nil
	default:
		return 0, linuxerr.ENOTTY
	}
}

func copyOutCString(ctx context.Context, io usermem.IO, addr hostarch.Addr, size int, s string) (uintptr, error) {
	if size <= 0 {
		return 0, linuxerr.EINVAL
	}
	raw := append([]byte(s), 0)
	if len(raw) > size {
		raw = raw[:size]
		raw[size-1] = 0
	}
	if _, err := io.CopyOut(ctx, addr, raw, usermem.IOOpts{}); err != nil {
		return 0, err
	}
	return uintptr(len(raw)), nil
}

func copyOutBitmap(ctx context.Context, io usermem.IO, addr hostarch.Addr, size int, bits []byte) (uintptr, error) {
	if size <= 0 {
		return 0, linuxerr.EINVAL
	}
	out := make([]byte, size)
	copy(out, bits)
	if _, err := io.CopyOut(ctx, addr, out, usermem.IOOpts{}); err != nil {
		return 0, err
	}
	return uintptr(size), nil
}

func (c *evdevFD) ioctlGetBit(ctx context.Context, io usermem.IO, addr hostarch.Addr, size int, ev uint32) (uintptr, error) {
	switch ev {
	case 0:
		return copyOutBitmap(ctx, io, addr, size, c.dev.spec.evBits)
	case evKey:
		return copyOutBitmap(ctx, io, addr, size, c.dev.spec.keyBits)
	case evRel:
		return copyOutBitmap(ctx, io, addr, size, c.dev.spec.relBits)
	case evAbs:
		return copyOutBitmap(ctx, io, addr, size, c.dev.spec.absBits)
	case evMsc, evSw, evLed, evSnd, evRep, evFF:
		return copyOutBitmap(ctx, io, addr, size, nil)
	default:
		return 0, linuxerr.EINVAL
	}
}

func (c *evdevFD) ioctlGetAbs(ctx context.Context, io usermem.IO, addr hostarch.Addr, size int, code uint16) error {
	c.dev.mu.Lock()
	info := c.dev.absState[code]
	c.dev.mu.Unlock()
	var buf [sizeAbsInfo]byte
	binary.LittleEndian.PutUint32(buf[0:4], uint32(info.value))
	binary.LittleEndian.PutUint32(buf[4:8], uint32(info.minimum))
	binary.LittleEndian.PutUint32(buf[8:12], uint32(info.maximum))
	binary.LittleEndian.PutUint32(buf[12:16], uint32(info.fuzz))
	binary.LittleEndian.PutUint32(buf[16:20], uint32(info.flat))
	binary.LittleEndian.PutUint32(buf[20:24], uint32(info.resolution))
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], size)
}

func (c *evdevFD) ioctlMTSlots(ctx context.Context, io usermem.IO, addr hostarch.Addr, size int) error {
	if size < 4 {
		return linuxerr.EINVAL
	}
	var hdr [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, hdr[:], 4); err != nil {
		return err
	}
	code := binary.LittleEndian.Uint32(hdr[:])
	nSlots := min(mtMaxSlots, (size-4)/4)
	out := make([]byte, 4+nSlots*4)
	copy(out[:4], hdr[:])
	c.dev.mu.Lock()
	for i := range nSlots {
		var val int32
		switch uint16(code) {
		case absMTTrackingID:
			val = c.dev.mtSlots[i].trackingID
		case absMTPositionX:
			val = c.dev.mtSlots[i].posX
		case absMTPositionY:
			val = c.dev.mtSlots[i].posY
		case absMTToolType:
			val = c.dev.mtSlots[i].toolType
		default:
			c.dev.mu.Unlock()
			return linuxerr.EINVAL
		}
		binary.LittleEndian.PutUint32(out[4+i*4:8+i*4], uint32(val))
	}
	c.dev.mu.Unlock()
	_, err := io.CopyOut(ctx, addr, out, usermem.IOOpts{})
	return err
}

func (c *evdevFD) ioctlGrab(grab int32) error {
	c.dev.mu.Lock()
	defer c.dev.mu.Unlock()
	if grab != 0 {
		if c.dev.grabber != nil && c.dev.grabber != c {
			return linuxerr.EBUSY
		}
		c.dev.grabber = c
		return nil
	}
	if c.dev.grabber == c {
		c.dev.grabber = nil
	}
	return nil
}
