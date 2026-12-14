//go:build linux || android

package vinput

import (
	"encoding/binary"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

type rawInputEvent struct {
	sec   int64
	usec  int64
	etype uint16
	code  uint16
	value int32
}

// Hub owns the 4 virtual evdev devices and pumps host input packets from socketPath.
type Hub struct {
	socketPath string
	monoClock  ktime.Clock
	realClock  ktime.Clock
	devs       [NumDevices]*evdevDevice

	closed atomic.Bool
	connMu sync.Mutex
	connFD int
}

// NewHub creates a virtual evdev hub backed by socketPath (<dir>/input).
// monoClock and realClock provide the guest kernel's CLOCK_MONOTONIC / CLOCK_REALTIME domains so
// libinput event timestamps match guest clock_gettime(CLOCK_MONOTONIC).
func NewHub(socketPath string, monoClock, realClock ktime.Clock) *Hub {
	h := &Hub{
		socketPath: socketPath,
		monoClock:  monoClock,
		realClock:  realClock,
		connFD:     -1,
	}
	specs := defaultDeviceSpecs()
	for i := range specs {
		h.devs[i] = newEvdevDevice(h, specs[i])
	}
	if socketPath != "" {
		go h.pumpLoop()
	}
	return h
}

// Register installs /dev/input/event0..3 (char 13:64..67, 0666) in vfsObj.
func (h *Hub) Register(vfsObj *vfs.VirtualFilesystem) error {
	for i, d := range h.devs {
		err := vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, d.spec.minor, d, &vfs.RegisterDeviceOptions{
			GroupName: "input",
			Pathname:  fmt.Sprintf("input/event%d", i),
			FilePerms: 0o666,
		})
		if err != nil {
			return err
		}
	}
	return nil
}

// Close stops the host input pump goroutine.
func (h *Hub) Close() {
	if !h.closed.CompareAndSwap(false, true) {
		return
	}
	h.connMu.Lock()
	fd := h.connFD
	h.connFD = -1
	h.connMu.Unlock()
	if fd >= 0 {
		_ = unix.Shutdown(fd, unix.SHUT_RDWR)
		_ = unix.Close(fd)
	}
}

func (h *Hub) pumpLoop() {
	buf := make([]byte, 4+64*sizeInputEvent)
	for !h.closed.Load() {
		fd, err := hostdev.DialSeqpacket(h.socketPath)
		if err != nil {
			if h.closed.Load() {
				return
			}
			time.Sleep(50 * time.Millisecond)
			continue
		}
		h.connMu.Lock()
		if h.closed.Load() {
			h.connMu.Unlock()
			_ = unix.Close(fd)
			return
		}
		h.connFD = fd
		h.connMu.Unlock()

		for !h.closed.Load() {
			n, _, _, _, rerr := unix.Recvmsg(fd, buf, nil, 0)
			if rerr != nil {
				if errors.Is(rerr, unix.EINTR) {
					continue
				}
				break
			}
			if n < 4 {
				if n == 0 {
					break
				}
				continue
			}
			h.dispatchPacket(buf[:n])
		}

		h.connMu.Lock()
		if h.connFD == fd {
			h.connFD = -1
		}
		h.connMu.Unlock()
		_ = unix.Close(fd)
		if !h.closed.Load() {
			time.Sleep(50 * time.Millisecond)
		}
	}
}

func (h *Hub) dispatchPacket(pkt []byte) {
	devIdx := pkt[0]
	if devIdx == PacketDevGeometry {
		if len(pkt) >= 12 {
			widthMM := binary.LittleEndian.Uint32(pkt[4:8])
			heightMM := binary.LittleEndian.Uint32(pkt[8:12])
			h.UpdateTouchGeometry(widthMM, heightMM)
		}
		return
	}
	if int(devIdx) >= NumDevices {
		return
	}
	count := int(pkt[1])
	if count == 0 || len(pkt) < 4+count*sizeInputEvent {
		return
	}
	events := make([]rawInputEvent, count)
	for i := range count {
		off := 4 + i*sizeInputEvent
		events[i] = rawInputEvent{
			sec:   int64(binary.LittleEndian.Uint64(pkt[off : off+8])),
			usec:  int64(binary.LittleEndian.Uint64(pkt[off+8 : off+16])),
			etype: binary.LittleEndian.Uint16(pkt[off+16 : off+18]),
			code:  binary.LittleEndian.Uint16(pkt[off+18 : off+20]),
			value: int32(binary.LittleEndian.Uint32(pkt[off+20 : off+24])),
		}
	}
	h.devs[devIdx].inject(events)
}

// UpdateTouchGeometry updates touchscreen absinfo resolution (units/mm).
func (h *Hub) UpdateTouchGeometry(widthMM, heightMM uint32) {
	if widthMM == 0 || heightMM == 0 {
		return
	}
	resX := int32(max(uint32(1), (absCoordMax+1)/widthMM))
	resY := int32(max(uint32(1), (absCoordMax+1)/heightMM))
	d := h.devs[DevTouch]
	d.mu.Lock()
	for _, code := range []uint16{absX, absMTPositionX} {
		info := d.absState[code]
		info.resolution = resX
		d.absState[code] = info
	}
	for _, code := range []uint16{absY, absMTPositionY} {
		info := d.absState[code]
		info.resolution = resY
		d.absState[code] = info
	}
	d.mu.Unlock()
}

// InjectEvents allows tests or in-process callers to feed evdev events directly.
func (h *Hub) InjectEvents(devIdx int, events []byte) error {
	if devIdx < 0 || devIdx >= NumDevices || len(events)%sizeInputEvent != 0 {
		return linuxerr.EINVAL
	}
	count := len(events) / sizeInputEvent
	out := make([]rawInputEvent, count)
	for i := range count {
		off := i * sizeInputEvent
		out[i] = rawInputEvent{
			sec:   int64(binary.LittleEndian.Uint64(events[off : off+8])),
			usec:  int64(binary.LittleEndian.Uint64(events[off+8 : off+16])),
			etype: binary.LittleEndian.Uint16(events[off+16 : off+18]),
			code:  binary.LittleEndian.Uint16(events[off+18 : off+20]),
			value: int32(binary.LittleEndian.Uint32(events[off+20 : off+24])),
		}
	}
	h.devs[devIdx].inject(out)
	return nil
}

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
	var monoSec, monoUsec, realSec, realUsec int64
	if d.hub.monoClock != nil {
		ns := max(int64(0), d.hub.monoClock.Now().Nanoseconds())
		monoSec = ns / 1_000_000_000
		monoUsec = (ns % 1_000_000_000) / 1_000
	} else {
		var monoTS unix.Timespec
		_ = unix.ClockGettime(unix.CLOCK_MONOTONIC, &monoTS)
		monoSec = int64(monoTS.Sec)
		monoUsec = int64(monoTS.Nsec / 1000)
	}
	if d.hub.realClock != nil {
		ns := max(int64(0), d.hub.realClock.Now().Nanoseconds())
		realSec = ns / 1_000_000_000
		realUsec = (ns % 1_000_000_000) / 1_000
	} else {
		realNow := time.Now()
		realSec = realNow.Unix()
		realUsec = int64(realNow.Nanosecond() / 1000)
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
		c.enqueue(events, monoSec, monoUsec, realSec, realUsec)
	}
}

// +stateify savable
type evdevFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev *evdevDevice `state:"nosave"`

	mu      sync.Mutex                  `state:"nosave"`
	clockID int32                       `state:"nosave"`
	ring    [ringCapacity]rawInputEvent `state:"nosave"`
	head    int                         `state:"nosave"`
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

func (c *evdevFD) enqueue(events []rawInputEvent, monoSec, monoUsec, realSec, realUsec int64) {
	c.mu.Lock()
	clockID := c.clockID
	for _, ev := range events {
		if ev.sec == 0 && ev.usec == 0 {
			if clockID == linux.CLOCK_MONOTONIC || clockID == linux.CLOCK_BOOTTIME {
				ev.sec = monoSec
				ev.usec = monoUsec
			} else {
				ev.sec = realSec
				ev.usec = realUsec
			}
		}
		if c.count == ringCapacity {
			c.head = (c.head + 1) % ringCapacity
			c.count--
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
	c.mu.Lock()
	if c.count == 0 {
		c.mu.Unlock()
		return 0, linuxerr.ErrWouldBlock
	}
	take := min(maxEvents, c.count)
	buf := make([]byte, take*sizeInputEvent)
	for i := range take {
		ev := c.ring[c.head]
		c.head = (c.head + 1) % ringCapacity
		c.count--
		off := i * sizeInputEvent
		binary.LittleEndian.PutUint64(buf[off:off+8], uint64(ev.sec))
		binary.LittleEndian.PutUint64(buf[off+8:off+16], uint64(ev.usec))
		binary.LittleEndian.PutUint16(buf[off+16:off+18], ev.etype)
		binary.LittleEndian.PutUint16(buf[off+18:off+20], ev.code)
		binary.LittleEndian.PutUint32(buf[off+20:off+24], uint32(ev.value))
	}
	c.mu.Unlock()
	n, err := dst.CopyOut(ctx, buf)
	return int64(n), err
}

func (c *evdevFD) Write(_ context.Context, src usermem.IOSequence, _ vfs.WriteOptions) (int64, error) {
	// Accept LED/SND writes cleanly as no-ops (libinput/compositors occasionally toggle keyboard LEDs).
	return src.NumBytes(), nil
}

func (c *evdevFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	cmd := args[1].Uint()
	if (cmd>>8)&0xff != evIocType {
		return 0, linuxerr.ENOTTY
	}
	nr := cmd & 0xff
	size := int((cmd >> 16) & 0x3fff)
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
		snap := append([]byte(nil), c.dev.keyState...)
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
		c.clockID = cid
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

// Verify ioctl task availability is not violated; suppress unused import if any.
var _ = kernel.TaskFromContext
