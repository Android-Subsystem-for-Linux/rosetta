//go:build linux || android

package v4l2

import (
	"fmt"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

// deviceBase holds common VFS registration, sysfs metadata, and host service
// dialing fields shared by DecoderDevice, EncoderDevice, and CameraDevice.
//
// +stateify savable
type deviceBase struct {
	socketPath string
	minor      uint32
	ensureHost EnsureHostFunc     `state:"nosave"`
	broker     *hostdev.AhbBroker `state:"nosave"`
}

func (b *deviceBase) register(vfsObj *vfs.VirtualFilesystem, dev vfs.Device) error {
	return vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, b.minor, dev, &vfs.RegisterDeviceOptions{
		GroupName: "video",
		Pathname:  fmt.Sprintf("video%d", b.minor),
		FilePerms: 0o666,
	})
}

func (b *deviceBase) sysfsNode(product string, isCaptureOnly bool) SysfsNode {
	return SysfsNode{
		Minor:         b.minor,
		Name:          fmt.Sprintf("video%d", b.minor),
		Product:       product,
		IsCaptureOnly: isCaptureOnly,
	}
}

// v4l2FDBase embeds gVisor VFS boilerplate, lock, waiter queue, and fatal error
// state shared by decoder, encoder, and camera V4L2 file descriptions.
//
// +stateify savable
type v4l2FDBase struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	mu       sync.Mutex   `state:"nosave"`
	wq       waiter.Queue `state:"nosave"`
	fatalErr error        `state:"nosave"`
}

func (b *v4l2FDBase) initFile(ctx context.Context, impl vfs.FileDescriptionImpl, mnt *vfs.Mount, dentry *vfs.Dentry, flags uint32) error {
	return b.file.Init(impl, flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	})
}

func (*v4l2FDBase) Epollable() bool                   { return true }
func (b *v4l2FDBase) EventUnregister(e *waiter.Entry) { b.wq.EventUnregister(e) }
func (b *v4l2FDBase) nonBlocking() bool               { return b.file.StatusFlags()&linux.O_NONBLOCK != 0 }

func (b *v4l2FDBase) registerWaiter(e *waiter.Entry, readiness func(waiter.EventMask) waiter.EventMask) error {
	b.wq.EventRegister(e)
	if ready := readiness(e.Mask()); ready != 0 {
		b.wq.Notify(ready)
	}
	return nil
}

func (b *v4l2FDBase) recordFatalError(err error, notifyMask waiter.EventMask) {
	b.mu.Lock()
	if b.fatalErr == nil {
		b.fatalErr = err
	}
	b.mu.Unlock()
	b.wq.Notify(notifyMask)
}

func (b *v4l2FDBase) waitStreamReadyLocked(t *kernel.Task, streaming *bool, hasItem func() bool) error {
	if !*streaming {
		return linuxerr.EINVAL
	}
	err := waitForQueueReady(t, &b.mu, &b.wq, b.nonBlocking(), func() bool {
		return !*streaming || hasItem() || b.fatalErr != nil
	})
	if err != nil {
		return err
	}
	if b.fatalErr != nil {
		return b.fatalErr
	}
	if !*streaming {
		return linuxerr.EINVAL
	}
	return nil
}

// m2mFDBase holds state and queue/event/session lifecycle logic shared by
// stateful V4L2 M2M codec file descriptions (videoFD and encoderFD).
//
// +stateify savable
type m2mFDBase struct {
	v4l2FDBase

	client *codecClient `state:"nosave"`

	sessionCreated    bool          `state:"nosave"`
	creating          bool          `state:"nosave"`
	createDone        chan struct{} `state:"nosave"`
	streamingOutput   bool          `state:"nosave"`
	streamingCap      bool          `state:"nosave"`
	draining          bool          `state:"nosave"`
	eosReached        bool          `state:"nosave"`
	lastBufSent       bool          `state:"nosave"`
	allowSourceChange bool          `state:"nosave"`

	outFourCC    uint32    `state:"nosave"`
	outWidth     uint32    `state:"nosave"`
	outHeight    uint32    `state:"nosave"`
	outSizeImage uint32    `state:"nosave"`
	capFourCC    uint32    `state:"nosave"`
	capWidth     uint32    `state:"nosave"`
	capHeight    uint32    `state:"nosave"`
	capSizeImage uint32    `state:"nosave"`
	color        v4l2Color `state:"nosave"`

	doneOutput  []uint32       `state:"nosave"`
	doneCapture []uint32       `state:"nosave"`
	outSeq      uint32         `state:"nosave"`
	capSeq      uint32         `state:"nosave"`
	events      v4l2EventQueue `state:"nosave"`
}

func (m *m2mFDBase) Readiness(mask waiter.EventMask) waiter.EventMask {
	m.mu.Lock()
	defer m.mu.Unlock()
	var ready waiter.EventMask
	if m.streamingOutput && len(m.doneOutput) > 0 {
		ready |= waiter.WritableEvents
	}
	if m.streamingCap && (len(m.doneCapture) > 0 || m.eosReached || m.fatalErr != nil) {
		ready |= waiter.ReadableEvents
	}
	if len(m.events.events) > 0 {
		ready |= waiter.EventPri
	}
	if m.fatalErr != nil {
		ready |= waiter.EventErr
	}
	return ready & mask
}

func (m *m2mFDBase) EventRegister(e *waiter.Entry) error {
	return m.registerWaiter(e, m.Readiness)
}

func (m *m2mFDBase) onEOS() {
	m.mu.Lock()
	m.eosReached = true
	mask := waiter.ReadableEvents
	if m.events.push(v4l2EventEOS, 0) {
		mask |= waiter.EventPri
	}
	m.mu.Unlock()
	m.wq.Notify(mask)
}

func (m *m2mFDBase) onFatalError(err error) {
	m.recordFatalError(err, waiter.ReadableEvents|waiter.WritableEvents|waiter.EventErr)
}

func (m *m2mFDBase) waitCreatingLocked() {
	for m.creating {
		done := m.createDone
		m.mu.Unlock()
		<-done
		m.mu.Lock()
	}
}

func (m *m2mFDBase) ensureSessionLocked(prepareLocked func() (func(*codecClient) error, error)) error {
	m.waitCreatingLocked()
	if m.sessionCreated {
		return nil
	}
	createRPC, err := prepareLocked()
	if err != nil {
		return err
	}
	client := m.client
	if client == nil {
		return linuxerr.EPIPE
	}
	done := make(chan struct{})
	m.creating = true
	m.createDone = done
	m.mu.Unlock()
	err = createRPC(client)
	m.mu.Lock()
	m.creating = false
	m.createDone = nil
	close(done)
	if err != nil {
		return err
	}
	if m.client != client {
		return linuxerr.EPIPE
	}
	m.sessionCreated = true
	return nil
}

func (m *m2mFDBase) destroySessionLocked(resetLocked func(), destroyFn func(*codecClient) error) {
	m.waitCreatingLocked()
	if !m.sessionCreated || m.client == nil {
		return
	}
	client := m.client
	m.sessionCreated = false
	if resetLocked != nil {
		resetLocked()
	}
	m.mu.Unlock()
	_ = destroyFn(client)
	m.mu.Lock()
}

func (m *m2mFDBase) ioctlSubscribeEvent(ctx context.Context, io usermem.IO, addr hostarch.Addr, sub bool) error {
	var buf [sizeEventSubscription]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.events.subscribe(hostdev.U32At(buf[:], 0), sub, m.allowSourceChange)
}

func (m *m2mFDBase) ioctlCodecCmd(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	cmdSize int, exec, pushEOSOnIdleStop bool,
	drainFn, flushFn func(*codecClient) error,
) error {
	var raw [sizeDecoderCmd]byte
	buf := raw[:cmdSize]
	if err := hostdev.CopyInStruct(ctx, io, addr, buf, len(buf)); err != nil {
		return err
	}
	switch hostdev.U32At(buf, 0) {
	case v4l2CodecCmdStop:
		if !exec {
			return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
		}
		m.mu.Lock()
		if !m.sessionCreated {
			m.eosReached = true
			mask := waiter.ReadableEvents
			if pushEOSOnIdleStop && m.events.push(v4l2EventEOS, 0) {
				mask |= waiter.EventPri
			}
			m.mu.Unlock()
			m.wq.Notify(mask)
			return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
		}
		m.draining = true
		client := m.client
		m.mu.Unlock()
		if client != nil {
			if err := drainFn(client); err != nil {
				return err
			}
		}
		return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
	case v4l2CodecCmdStart:
		if exec {
			m.mu.Lock()
			needFlush := (m.draining || m.eosReached) && m.sessionCreated && m.client != nil
			client := m.client
			m.draining = false
			m.eosReached = false
			m.lastBufSent = false
			m.mu.Unlock()
			if needFlush {
				if err := flushFn(client); err != nil {
					return err
				}
			}
		}
		return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
	default:
		return linuxerr.EINVAL
	}
}

func (m *m2mFDBase) popDoneOutputLocked(t *kernel.Task) (uint32, error) {
	if err := m.waitStreamReadyLocked(t, &m.streamingOutput, func() bool {
		return len(m.doneOutput) > 0
	}); err != nil {
		return 0, err
	}
	idx := m.doneOutput[0]
	m.doneOutput = m.doneOutput[1:]
	return idx, nil
}

func (m *m2mFDBase) dqbufCaptureLocked(
	t *kernel.Task, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType uint32,
	numSlots func() int,
	slotAt func(int) (*queueSlot, int64, uint32),
	slotFlags func(uint32) (isKeyframe, isEOS bool),
) error {
	if err := m.waitStreamReadyLocked(t, &m.streamingCap, func() bool {
		return len(m.doneCapture) > 0 || m.eosReached
	}); err != nil {
		return err
	}
	if len(m.doneCapture) == 0 && m.eosReached {
		if m.lastBufSent {
			return linuxerr.EPIPE
		}
		for i := range numSlots() {
			s, _, _ := slotAt(i)
			if s.queued {
				s.queued = false
				s.sentHost = false
				m.lastBufSent = true
				hostdev.Put32(buf, 0, s.index)
				return s.writeBuffer(t, io, addr, buf, bufType, v4l2BufFlagTimestampCopy, v4l2BufFlagLast, 0, 0, m.capSeq)
			}
		}
		m.lastBufSent = true
		return linuxerr.EPIPE
	}
	idx := m.doneCapture[0]
	m.doneCapture = m.doneCapture[1:]
	s, ptsUs, rawFlags := slotAt(int(idx))
	s.done = false
	var extra uint32
	isKeyframe, isEOS := slotFlags(rawFlags)
	if isKeyframe {
		extra |= v4l2BufFlagKeyframe
	}
	if (isEOS || (m.eosReached && len(m.doneCapture) == 0)) && !m.lastBufSent {
		extra |= v4l2BufFlagLast
		m.lastBufSent = true
	}
	hostdev.Put32(buf, 0, idx)
	return s.writeBuffer(t, io, addr, buf, bufType, v4l2BufFlagTimestampCopy, extra, s.bytesUsed, ptsUs, s.sequence)
}

func (m *m2mFDBase) beginStreamOffLocked(isOutput bool) (*codecClient, bool) {
	if isOutput {
		m.streamingOutput = false
		m.doneOutput = nil
		m.draining = false
	} else {
		m.streamingCap = false
		m.doneCapture = nil
	}
	m.eosReached = false
	m.lastBufSent = false
	return m.client, m.sessionCreated && m.client != nil
}

// queueSlot holds buffer queue state shared by decoder, encoder, and camera slots.
type queueSlot struct {
	index      uint32
	mmapOffset uint64
	length     uint64
	obj        *mmapObject
	mapped     bool
	queued     bool
	sentHost   bool
	done       bool
	bytesUsed  uint32
	sequence   uint32
}

func (s *queueSlot) configureMMap(opts *memmap.MMapOpts) error {
	if err := configureSlotMMap(opts, s.obj, 0); err != nil {
		return err
	}
	s.mapped = true
	return nil
}

func (s *queueSlot) stateFlags(tsFlag uint32) uint32 {
	return slotStateFlags(tsFlag, s.mapped, s.queued, s.done)
}

func (s *queueSlot) resetQueueState() {
	s.queued, s.sentHost, s.done = false, false, false
}

func (s *queueSlot) decRefObj(ctx context.Context) {
	if s.obj != nil {
		s.obj.DecRef(ctx)
	}
}

// validatePlaneOffset enforces Linux V4L2 MPLANE invariants: bytesused includes data_offset,
// and bytesused == 0 is only valid when data_offset == 0.
func validatePlaneOffset(dataOffset, bytesUsed uint32) error {
	if dataOffset > 0 && dataOffset >= bytesUsed {
		return linuxerr.EINVAL
	}
	return nil
}

func (s *queueSlot) writeBuffer(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, tsFlag, extraFlags, bytesUsed uint32, ptsUs int64, seq uint32,
) error {
	return s.writeBufferAt(ctx, io, addr, buf, bufType, tsFlag, extraFlags, 0, bytesUsed, ptsUs, seq)
}

func (s *queueSlot) writeBufferAt(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, tsFlag, extraFlags, dataOffset, bytesUsed uint32, ptsUs int64, seq uint32,
) error {
	return writeBufferOutPlanes(ctx, io, addr, buf, bufType, v4l2MemoryMmap, s.stateFlags(tsFlag)|extraFlags, ptsUs, seq, []bufferPlaneData{{
		bytesUsed:  bytesUsed,
		length:     uint32(s.length),
		memOrFD:    uint32(s.mmapOffset),
		dataOffset: dataOffset,
	}})
}

func (s *queueSlot) queueCaptureLocked(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, tsFlag uint32,
	shouldSend bool,
	sendFn func() error,
) error {
	if s.queued {
		return linuxerr.EINVAL
	}
	s.queued = true
	s.done = false
	s.sentHost = false
	s.bytesUsed = 0
	if shouldSend {
		if err := sendFn(); err != nil {
			s.queued = false
			return err
		}
	}
	return s.writeBuffer(ctx, io, addr, buf, bufType, tsFlag, 0, 0, 0, s.sequence)
}

func allocQueueSlots(count uint32, mmapBase, aligned uint64, memfdName string, inodeBase uint64) ([]queueSlot, error) {
	slots := make([]queueSlot, 0, count)
	offset := mmapBase
	for i := range count {
		var obj *mmapObject
		if memfdName != "" {
			var err error
			obj, err = allocMemfdMmapObject(memfdName, inodeBase+uint64(i), aligned)
			if err != nil {
				for j := range slots {
					slots[j].decRefObj(context.Background())
				}
				return nil, err
			}
		}
		slots = append(slots, queueSlot{
			index:      i,
			mmapOffset: offset,
			length:     aligned,
			obj:        obj,
		})
		offset += aligned
	}
	return slots, nil
}

func streamOnM2MQueueLocked(
	streaming *bool,
	lastBufSent *bool,
	numSlots func() int,
	ensureSession func() error,
	registerSlots func() error,
	sendPending func(i int) error,
) error {
	if numSlots() == 0 {
		return linuxerr.EINVAL
	}
	if *streaming {
		return nil
	}
	if err := ensureSession(); err != nil {
		return err
	}
	if numSlots() == 0 {
		return linuxerr.EINVAL
	}
	if *streaming {
		return nil
	}
	if registerSlots != nil {
		if err := registerSlots(); err != nil {
			return err
		}
		if *streaming {
			return nil
		}
		if numSlots() == 0 {
			return linuxerr.EINVAL
		}
	}
	*streaming = true
	if lastBufSent != nil {
		*lastBufSent = false
	}
	for i := 0; *streaming && i < numSlots(); i++ {
		if err := sendPending(i); err != nil {
			*streaming = false
			return err
		}
	}
	return nil
}

func closeOptFD(fd *int) {
	if *fd >= 0 {
		_ = unix.Close(*fd)
		*fd = -1
	}
}

func dupOptFenceFD(fd int) (int, error) {
	if fd < 0 {
		return -1, nil
	}
	return unix.FcntlInt(uintptr(fd), unix.F_DUPFD_CLOEXEC, 0)
}
