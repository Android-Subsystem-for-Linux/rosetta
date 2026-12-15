//go:build linux || android

package hostdev

import (
	"encoding/binary"
	"sync"
	"sync/atomic"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const sizeSyncMergeData = 48

// HostFence wraps one host eventfd or sync_file FD (or an asynchronously
// completed KMS present fence) and bridges its POLLIN readiness into gVisor
// waiter.Queues via fdnotifier.
type HostFence struct {
	refs      atomic.Int32
	signaled  atomic.Bool
	timestamp atomic.Int64

	mu         sync.Mutex
	hostFD     int
	completing bool
	closed     bool
	watching   bool
	wantWatch  bool
	rawQueue   waiter.Queue
	rawEntry   waiter.Entry
	subQueue   waiter.Queue
}

// NewHostFence takes ownership of hostFD and wraps it as a refcounted HostFence.
func NewHostFence(hostFD int) (*HostFence, error) {
	f := &HostFence{hostFD: hostFD}
	f.refs.Store(1)
	f.rawEntry.Init(fenceCallback{fence: f}, waiter.ReadableEvents)
	if err := fdnotifier.AddFD(int32(hostFD), &f.rawQueue); err != nil {
		_ = unix.Close(hostFD)
		return nil, err
	}
	return f, nil
}

// NewCompletableFence creates an unsignaled HostFence with no host FD yet.
// Call Complete(presentFD) later to bind a host sync_file FD or signal immediately.
func NewCompletableFence() *HostFence {
	f := &HostFence{hostFD: -1}
	f.refs.Store(1)
	f.rawEntry.Init(fenceCallback{fence: f}, waiter.ReadableEvents)
	return f
}

func (f *HostFence) tryIncRef() bool {
	for {
		cur := f.refs.Load()
		if cur <= 0 {
			return false
		}
		if f.refs.CompareAndSwap(cur, cur+1) {
			return true
		}
	}
}

// Complete resolves a completable HostFence. If hostFD < 0, the fence signals
// immediately; otherwise ownership of hostFD is adopted and the fence signals
// when hostFD becomes readable. Safe to call after all guest references drop.
func (f *HostFence) Complete(hostFD int) {
	if hostFD < 0 {
		f.markSignaled()
		return
	}
	if !f.tryIncRef() {
		_ = unix.Close(hostFD)
		return
	}
	defer f.DecRef()

	f.mu.Lock()
	if f.closed || f.signaled.Load() || f.hostFD >= 0 || f.completing {
		f.mu.Unlock()
		_ = unix.Close(hostFD)
		return
	}
	f.completing = true
	f.mu.Unlock()

	if err := fdnotifier.AddFD(int32(hostFD), &f.rawQueue); err != nil {
		f.mu.Lock()
		f.completing = false
		f.mu.Unlock()
		_ = unix.Close(hostFD)
		f.markSignaled()
		return
	}

	f.mu.Lock()
	f.completing = false
	if f.closed || f.signaled.Load() {
		f.mu.Unlock()
		fdnotifier.RemoveFD(int32(hostFD))
		_ = unix.Close(hostFD)
		return
	}
	f.hostFD = hostFD
	needWatch := f.wantWatch && !f.watching
	if needWatch {
		f.rawQueue.EventRegister(&f.rawEntry)
		f.watching = true
	}
	f.mu.Unlock()

	if needWatch {
		_ = fdnotifier.UpdateFD(int32(hostFD))
	}
	if f.IsSignaled() {
		f.markSignaled()
	}
}

type fenceCallback struct {
	fence *HostFence
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT call back into fdnotifier.
func (cb fenceCallback) NotifyEvent(waiter.EventMask) {
	cb.fence.markSignaled()
}

func (f *HostFence) IncRef() {
	f.refs.Add(1)
}

func (f *HostFence) DecRef() {
	if f.refs.Add(-1) != 0 {
		return
	}
	f.mu.Lock()
	f.closed = true
	fd := f.hostFD
	f.hostFD = -1
	if f.watching {
		f.rawQueue.EventUnregister(&f.rawEntry)
		f.watching = false
	}
	f.mu.Unlock()
	if fd >= 0 {
		fdnotifier.RemoveFD(int32(fd))
		_ = unix.Close(fd)
	}
}

func (f *HostFence) HostFDValue() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.hostFD
}

func (f *HostFence) Timestamp() uint64 {
	return uint64(f.timestamp.Load())
}

func (f *HostFence) markSignaled() {
	if f.signaled.CompareAndSwap(false, true) {
		f.timestamp.Store(time.Now().UnixNano())
	}
	f.subQueue.Notify(waiter.ReadableEvents)
}

func (f *HostFence) IsSignaled() bool {
	if f.signaled.Load() {
		return true
	}
	f.mu.Lock()
	fd := f.hostFD
	if fd < 0 {
		f.mu.Unlock()
		return f.signaled.Load()
	}
	ready := fdnotifier.NonBlockingPoll(int32(fd), waiter.ReadableEvents|waiter.EventErr|waiter.EventHUp)
	f.mu.Unlock()
	if ready != 0 {
		if f.signaled.CompareAndSwap(false, true) {
			f.timestamp.Store(time.Now().UnixNano())
		}
		return true
	}
	return false
}

func (f *HostFence) ensureWatch() {
	if f.signaled.Load() {
		return
	}
	f.mu.Lock()
	f.wantWatch = true
	fd := f.hostFD
	needUpdate := false
	if fd >= 0 && !f.watching {
		f.rawQueue.EventRegister(&f.rawEntry)
		f.watching = true
		needUpdate = true
	}
	f.mu.Unlock()
	if needUpdate {
		_ = fdnotifier.UpdateFD(int32(fd))
	}
}

func (f *HostFence) Register(e *waiter.Entry) {
	f.subQueue.EventRegister(e)
	f.ensureWatch()
	if f.IsSignaled() {
		f.subQueue.Notify(waiter.ReadableEvents)
	}
}

func (f *HostFence) Unregister(e *waiter.Entry) {
	f.subQueue.EventUnregister(e)
}

func (f *HostFence) WaitTask(t *kernel.Task) error {
	if f.IsSignaled() {
		return nil
	}
	e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	f.Register(&e)
	defer f.Unregister(&e)
	for !f.IsSignaled() {
		if err := t.Block(ch); err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
	return nil
}

// SyncFileFD implements a Linux sync_file guest FD shared across virtgpu and v4l2.
//
// +stateify savable
type SyncFileFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	name   string
	driver string
	fences []*HostFence   `state:"nosave"`
	mu     sync.Mutex     `state:"nosave"`
	wq     waiter.Queue   `state:"nosave"`
	hooks  []waiter.Entry `state:"nosave"`
	hooked bool           `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*SyncFileFD)(nil)

// NewSyncFileFD creates a Linux sync_file VFS FD backed by fences (incrementing
// each fence's refcount). An empty slice creates an already-signaled sync_file.
func NewSyncFileFD(t *kernel.Task, name, driver string, fences []*HostFence) (*vfs.FileDescription, error) {
	if driver == "" {
		driver = "virtio_gpu"
	}
	sf := &SyncFileFD{
		name:   name,
		driver: driver,
		fences: make([]*HostFence, 0, len(fences)),
	}
	for _, f := range fences {
		if f == nil {
			continue
		}
		f.IncRef()
		sf.fences = append(sf.fences, f)
	}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("sync_file")
	defer vd.DecRef(t)
	if err := sf.file.Init(sf, linux.O_RDONLY, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		sf.releaseFences()
		return nil, err
	}
	return &sf.file, nil
}

// Fences returns the underlying HostFences (borrowed for the lifetime of sf).
func (sf *SyncFileFD) Fences() []*HostFence {
	return sf.fences
}

func (sf *SyncFileFD) releaseFences() {
	sf.mu.Lock()
	hooked := sf.hooked
	hooks := sf.hooks
	sf.hooked = false
	sf.hooks = nil
	sf.mu.Unlock()
	if hooked {
		for i, f := range sf.fences {
			f.Unregister(&hooks[i])
		}
	}
	for _, f := range sf.fences {
		f.DecRef()
	}
}

func (sf *SyncFileFD) Release(context.Context) {
	sf.releaseFences()
}

type mergedFenceCallback struct {
	efd        int
	fired      *atomic.Bool
	remaining  *atomic.Int32
	signaledCh chan<- struct{}
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT call back into fdnotifier.
func (cb *mergedFenceCallback) NotifyEvent(waiter.EventMask) {
	if !cb.fired.CompareAndSwap(false, true) {
		return
	}
	if cb.remaining.Add(-1) == 0 {
		var one [8]byte
		one[0] = 1
		_, _ = unix.Write(cb.efd, one[:])
		select {
		case cb.signaledCh <- struct{}{}:
		default:
		}
	}
}

// ExportFencesHostFD returns a host pollable FD (sync_file or eventfd)
// representing the completion of all fences. When signaledFD is false and every
// fence is already signaled, it returns (-1, nil, nil).
func ExportFencesHostFD(fences []*HostFence, signaledFD bool) (int, func(bool), error) {
	var pending []*HostFence
	for _, f := range fences {
		if f != nil && !f.IsSignaled() {
			pending = append(pending, f)
		}
	}
	if len(pending) == 0 {
		if !signaledFD {
			return -1, nil, nil
		}
		efd, err := unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
		if err != nil {
			return -1, nil, err
		}
		return efd, func(bool) { _ = unix.Close(efd) }, nil
	}
	if len(pending) == 1 {
		if fd := pending[0].HostFDValue(); fd >= 0 {
			return fd, nil, nil
		}
		// Completable fence with no host FD yet: bridge via eventfd waiter.
		return exportMergedFences(pending)
	}
	return exportMergedFences(pending)
}

func exportMergedFences(pending []*HostFence) (int, func(bool), error) {
	efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		return -1, nil, err
	}
	sentCh := make(chan bool, 1)
	signaledCh := make(chan struct{}, 1)
	hooks := make([]waiter.Entry, len(pending))
	fired := make([]atomic.Bool, len(pending))
	var remaining atomic.Int32
	remaining.Store(int32(len(pending)))

	for i, f := range pending {
		f.IncRef()
		hooks[i].Init(&mergedFenceCallback{
			efd:        efd,
			fired:      &fired[i],
			remaining:  &remaining,
			signaledCh: signaledCh,
		}, waiter.ReadableEvents)
	}
	go func() {
		if sent := <-sentCh; sent {
			<-signaledCh
		}
		for i, f := range pending {
			f.Unregister(&hooks[i])
			f.DecRef()
		}
		_ = unix.Close(efd)
	}()
	for i, f := range pending {
		f.Register(&hooks[i])
	}
	return efd, func(sent bool) { sentCh <- sent }, nil
}

func (sf *SyncFileFD) IsSignaled() bool {
	for _, f := range sf.fences {
		if !f.IsSignaled() {
			return false
		}
	}
	return true
}

func (sf *SyncFileFD) WaitTask(t *kernel.Task) error {
	for _, f := range sf.fences {
		if err := f.WaitTask(t); err != nil {
			return err
		}
	}
	return nil
}

type syncFileFanIn struct {
	sf *SyncFileFD
}

func (cb syncFileFanIn) NotifyEvent(waiter.EventMask) {
	if cb.sf.IsSignaled() {
		cb.sf.wq.Notify(waiter.ReadableEvents)
	}
}

func (sf *SyncFileFD) ensureHooked() {
	sf.mu.Lock()
	if sf.hooked || len(sf.fences) == 0 {
		sf.mu.Unlock()
		return
	}
	sf.hooks = make([]waiter.Entry, len(sf.fences))
	for i := range sf.fences {
		sf.hooks[i].Init(syncFileFanIn{sf: sf}, waiter.ReadableEvents)
	}
	sf.hooked = true
	fences := sf.fences
	hooks := sf.hooks
	sf.mu.Unlock()
	for i, f := range fences {
		f.Register(&hooks[i])
	}
}

func (*SyncFileFD) Epollable() bool { return true }

func (sf *SyncFileFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	if sf.IsSignaled() {
		return waiter.ReadableEvents & mask
	}
	return 0
}

func (sf *SyncFileFD) EventRegister(e *waiter.Entry) error {
	sf.wq.EventRegister(e)
	sf.ensureHooked()
	if sf.IsSignaled() {
		sf.wq.Notify(waiter.ReadableEvents)
	}
	return nil
}

func (sf *SyncFileFD) EventUnregister(e *waiter.Entry) {
	sf.wq.EventUnregister(e)
}

func (sf *SyncFileFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	switch args[1].Uint() {
	case SyncIocFileInfo:
		return 0, sf.ioctlFileInfo(ctx, io, args[2].Pointer())
	case SyncIocMerge:
		return 0, sf.ioctlMerge(t, io, args[2].Pointer())
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (sf *SyncFileFD) ioctlFileInfo(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [SizeSyncFileInfo]byte
	if err := CopyInStruct(ctx, io, addr, buf[:], SizeSyncFileInfo); err != nil {
		return err
	}
	if binary.LittleEndian.Uint32(buf[36:40]) != 0 || binary.LittleEndian.Uint32(buf[44:48]) != 0 {
		return linuxerr.EINVAL
	}
	requested := binary.LittleEndian.Uint32(buf[40:44])
	fencePtr := hostarch.Addr(binary.LittleEndian.Uint64(buf[48:56]))

	numFences := uint32(len(sf.fences))
	if numFences == 0 {
		numFences = 1
	}
	if requested > 0 {
		if requested < numFences {
			return linuxerr.EINVAL
		}
		out := make([]byte, int(numFences)*SizeSyncFenceInfo)
		if len(sf.fences) == 0 {
			fillFenceInfo(out[0:SizeSyncFenceInfo], sf.name, sf.driver, true, 0)
		} else {
			for i, f := range sf.fences {
				sig := f.IsSignaled()
				fillFenceInfo(out[i*SizeSyncFenceInfo:(i+1)*SizeSyncFenceInfo], sf.name, sf.driver, sig, f.Timestamp())
			}
		}
		if _, err := io.CopyOut(ctx, fencePtr, out, usermem.IOOpts{}); err != nil {
			return err
		}
	}

	clear(buf[:32])
	copy(buf[:31], sf.name)
	status := uint32(0)
	if sf.IsSignaled() {
		status = 1
	}
	binary.LittleEndian.PutUint32(buf[32:36], status)
	binary.LittleEndian.PutUint32(buf[36:40], 0)
	binary.LittleEndian.PutUint32(buf[40:44], numFences)
	return CopyOutStruct(ctx, io, addr, buf[:], SizeSyncFileInfo)
}

func fillFenceInfo(dst []byte, name, driver string, signaled bool, ts uint64) {
	copy(dst[0:31], name)
	copy(dst[32:63], driver)
	if signaled {
		binary.LittleEndian.PutUint32(dst[64:68], 1)
		binary.LittleEndian.PutUint64(dst[72:80], ts)
	}
}

func (sf *SyncFileFD) ioctlMerge(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeSyncMergeData]byte
	if err := CopyInStruct(t, io, addr, buf[:], sizeSyncMergeData); err != nil {
		return err
	}
	if binary.LittleEndian.Uint32(buf[40:44]) != 0 || binary.LittleEndian.Uint32(buf[44:48]) != 0 {
		return linuxerr.EINVAL
	}
	fd2 := int32(binary.LittleEndian.Uint32(buf[32:36]))
	otherFile := t.GetFile(fd2)
	if otherFile == nil {
		return linuxerr.EINVAL
	}
	defer otherFile.DecRef(t)
	other, ok := otherFile.Impl().(*SyncFileFD)
	if !ok {
		return linuxerr.EINVAL
	}
	merged := make([]*HostFence, 0, len(sf.fences)+len(other.fences))
	for _, f := range sf.fences {
		if !f.IsSignaled() {
			merged = append(merged, f)
		}
	}
	for _, f := range other.fences {
		if !f.IsSignaled() {
			merged = append(merged, f)
		}
	}
	nameEnd := 0
	for nameEnd < 32 && buf[nameEnd] != 0 {
		nameEnd++
	}
	name := string(buf[:nameEnd])
	if name == "" {
		name = sf.name
	}
	desc, err := NewSyncFileFD(t, name, sf.driver, merged)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	num, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: true})
	if err != nil {
		return err
	}
	binary.LittleEndian.PutUint32(buf[36:40], uint32(num))
	if err := CopyOutStruct(t, io, addr, buf[:], sizeSyncMergeData); err != nil {
		if removed := t.FDTable().Remove(t, num); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}
