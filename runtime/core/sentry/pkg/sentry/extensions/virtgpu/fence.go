//go:build linux || android

package virtgpu

import (
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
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

// hostFence wraps one host eventfd or sync_file FD returned by Kumquat and
// bridges its POLLIN readiness into gVisor waiter.Queues via fdnotifier.
type hostFence struct {
	refs      atomic.Int32
	signaled  atomic.Bool
	timestamp atomic.Int64

	mu       sync.Mutex
	hostFD   int
	watching bool
	rawQueue waiter.Queue
	rawEntry waiter.Entry
	subQueue waiter.Queue
}

func newHostFence(hostFD int) (*hostFence, error) {
	f := &hostFence{hostFD: hostFD}
	f.refs.Store(1)
	f.rawEntry.Init(fenceCallback{fence: f}, waiter.ReadableEvents)
	if err := fdnotifier.AddFD(int32(hostFD), &f.rawQueue); err != nil {
		_ = unix.Close(hostFD)
		return nil, err
	}
	return f, nil
}

type fenceCallback struct {
	fence *hostFence
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT call back into fdnotifier.
func (cb fenceCallback) NotifyEvent(waiter.EventMask) {
	cb.fence.markSignaled()
}

func (f *hostFence) incRef() {
	f.refs.Add(1)
}

func (f *hostFence) decRef() {
	if f.refs.Add(-1) != 0 {
		return
	}
	f.mu.Lock()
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

func (f *hostFence) hostFDValue() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.hostFD
}

func (f *hostFence) markSignaled() {
	if f.signaled.CompareAndSwap(false, true) {
		f.timestamp.Store(time.Now().UnixNano())
	}
	f.subQueue.Notify(waiter.ReadableEvents)
}

func (f *hostFence) isSignaled() bool {
	if f.signaled.Load() {
		return true
	}
	f.mu.Lock()
	fd := f.hostFD
	if fd < 0 {
		f.mu.Unlock()
		return f.signaled.Load()
	}
	pfd := [1]unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}
	n, err := unix.Poll(pfd[:], 0)
	f.mu.Unlock()
	if err == nil && n > 0 && pfd[0].Revents&(unix.POLLIN|unix.POLLERR|unix.POLLHUP) != 0 {
		if f.signaled.CompareAndSwap(false, true) {
			f.timestamp.Store(time.Now().UnixNano())
		}
		return true
	}
	return false
}

func (f *hostFence) ensureWatch() {
	if f.signaled.Load() {
		return
	}
	f.mu.Lock()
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

func (f *hostFence) register(e *waiter.Entry) {
	f.subQueue.EventRegister(e)
	f.ensureWatch()
	if f.isSignaled() {
		f.subQueue.Notify(waiter.ReadableEvents)
	}
}

func (f *hostFence) unregister(e *waiter.Entry) {
	f.subQueue.EventUnregister(e)
}

func (f *hostFence) waitTask(t *kernel.Task) error {
	if f.isSignaled() {
		return nil
	}
	e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	f.register(&e)
	defer f.unregister(&e)
	for !f.isSignaled() {
		if err := t.Block(ch); err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
	return nil
}

// syncFileFD implements a Linux sync_file guest FD backed by one or more hostFences.
//
// +stateify savable
type syncFileFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	name   string
	fences []*hostFence   `state:"nosave"`
	mu     sync.Mutex     `state:"nosave"`
	wq     waiter.Queue   `state:"nosave"`
	hooks  []waiter.Entry `state:"nosave"`
	hooked bool           `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*syncFileFD)(nil)

func newSyncFileFD(t *kernel.Task, name string, fences []*hostFence) (*vfs.FileDescription, error) {
	sf := &syncFileFD{
		name:   name,
		fences: make([]*hostFence, 0, len(fences)),
	}
	for _, f := range fences {
		f.incRef()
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

func (sf *syncFileFD) releaseFences() {
	sf.mu.Lock()
	hooked := sf.hooked
	hooks := sf.hooks
	sf.hooked = false
	sf.hooks = nil
	sf.mu.Unlock()
	if hooked {
		for i, f := range sf.fences {
			f.unregister(&hooks[i])
		}
	}
	for _, f := range sf.fences {
		f.decRef()
	}
}

func (sf *syncFileFD) Release(context.Context) {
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

// ExportHostFD returns a host pollable FD (eventfd / sync_file) signaling when
// every fence in sf has signaled. Single-fence sync_files borrow the underlying
// hostFence FD; receivers must close it on POLLIN without draining it via read.
func (sf *syncFileFD) ExportHostFD() (int, func(bool), error) {
	return exportFencesHostFD(sf.fences, true)
}

// exportFencesHostFD returns a host pollable FD representing the completion of
// all fences. When signaledFD is false and every fence is already signaled, it
// returns (-1, nil, nil) so callers can signal immediately without an eventfd.
func exportFencesHostFD(fences []*hostFence, signaledFD bool) (int, func(bool), error) {
	var pending []*hostFence
	for _, f := range fences {
		if !f.isSignaled() {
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
		if fd := pending[0].hostFDValue(); fd >= 0 {
			return fd, nil, nil
		}
		if !signaledFD {
			return -1, nil, nil
		}
		efd, err := unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
		if err != nil {
			return -1, nil, err
		}
		return efd, func(bool) { _ = unix.Close(efd) }, nil
	}
	return exportMergedFences(pending)
}

func exportMergedFences(pending []*hostFence) (int, func(bool), error) {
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
		f.incRef()
		hooks[i].Init(&mergedFenceCallback{
			efd:        efd,
			fired:      &fired[i],
			remaining:  &remaining,
			signaledCh: signaledCh,
		}, waiter.ReadableEvents)
	}
	// Perform unregister, decRef, and close outside fdnotifier's lock and only
	// after sendmsg completes so efd stays valid even if all fences fire early.
	go func() {
		if sent := <-sentCh; sent {
			<-signaledCh
		}
		for i, f := range pending {
			f.unregister(&hooks[i])
			f.decRef()
		}
		_ = unix.Close(efd)
	}()
	for i, f := range pending {
		f.register(&hooks[i])
	}
	return efd, func(sent bool) { sentCh <- sent }, nil
}

func (sf *syncFileFD) isSignaled() bool {
	for _, f := range sf.fences {
		if !f.isSignaled() {
			return false
		}
	}
	return true
}

func (sf *syncFileFD) waitTask(t *kernel.Task) error {
	for _, f := range sf.fences {
		if err := f.waitTask(t); err != nil {
			return err
		}
	}
	return nil
}

type syncFileFanIn struct {
	sf *syncFileFD
}

func (cb syncFileFanIn) NotifyEvent(waiter.EventMask) {
	if cb.sf.isSignaled() {
		cb.sf.wq.Notify(waiter.ReadableEvents)
	}
}

func (sf *syncFileFD) ensureHooked() {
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
		f.register(&hooks[i])
	}
}

func (sf *syncFileFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	if sf.isSignaled() {
		return waiter.ReadableEvents & mask
	}
	return 0
}

func (sf *syncFileFD) EventRegister(e *waiter.Entry) error {
	sf.wq.EventRegister(e)
	sf.ensureHooked()
	if sf.isSignaled() {
		sf.wq.Notify(waiter.ReadableEvents)
	}
	return nil
}

func (sf *syncFileFD) EventUnregister(e *waiter.Entry) {
	sf.wq.EventUnregister(e)
}

func (sf *syncFileFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	switch args[1].Uint() {
	case hostdev.SyncIocFileInfo:
		return 0, sf.ioctlFileInfo(ctx, io, args[2].Pointer())
	case hostdev.SyncIocMerge:
		return 0, sf.ioctlMerge(t, io, args[2].Pointer())
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (sf *syncFileFD) ioctlFileInfo(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [hostdev.SizeSyncFileInfo]byte
	if err := copyInStruct(ctx, io, addr, buf[:], hostdev.SizeSyncFileInfo); err != nil {
		return err
	}
	if u32At(buf[:], 36) != 0 || u32At(buf[:], 44) != 0 {
		return linuxerr.EINVAL
	}
	requested := u32At(buf[:], 40)
	fencePtr := hostarch.Addr(u64At(buf[:], 48))

	numFences := uint32(len(sf.fences))
	if numFences == 0 {
		numFences = 1
	}
	if requested > 0 {
		if requested < numFences {
			return linuxerr.EINVAL
		}
		out := make([]byte, int(numFences)*hostdev.SizeSyncFenceInfo)
		if len(sf.fences) == 0 {
			fillFenceInfo(out[0:hostdev.SizeSyncFenceInfo], sf.name, true, 0)
		} else {
			for i, f := range sf.fences {
				sig := f.isSignaled()
				fillFenceInfo(out[i*hostdev.SizeSyncFenceInfo:(i+1)*hostdev.SizeSyncFenceInfo], sf.name, sig, uint64(f.timestamp.Load()))
			}
		}
		if _, err := io.CopyOut(ctx, fencePtr, out, usermem.IOOpts{}); err != nil {
			return err
		}
	}

	clear(buf[:32])
	copy(buf[:31], sf.name)
	status := uint32(0)
	if sf.isSignaled() {
		status = 1
	}
	put32(buf[:], 32, status)
	put32(buf[:], 36, 0)
	put32(buf[:], 40, numFences)
	return copyOutStruct(ctx, io, addr, buf[:], hostdev.SizeSyncFileInfo)
}

func fillFenceInfo(dst []byte, name string, signaled bool, ts uint64) {
	copy(dst[0:31], name)
	copy(dst[32:63], "virtio_gpu")
	if signaled {
		put32(dst, 64, 1)
		put64(dst, 72, ts)
	}
}

func (sf *syncFileFD) ioctlMerge(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeSyncMergeData]byte
	if err := copyInStruct(t, io, addr, buf[:], sizeSyncMergeData); err != nil {
		return err
	}
	if u32At(buf[:], 40) != 0 || u32At(buf[:], 44) != 0 {
		return linuxerr.EINVAL
	}
	fd2 := int32(u32At(buf[:], 32))
	otherFile := t.GetFile(fd2)
	if otherFile == nil {
		return linuxerr.EINVAL
	}
	defer otherFile.DecRef(t)
	other, ok := otherFile.Impl().(*syncFileFD)
	if !ok {
		return linuxerr.EINVAL
	}
	merged := make([]*hostFence, 0, len(sf.fences)+len(other.fences))
	for _, f := range sf.fences {
		if !f.isSignaled() {
			merged = append(merged, f)
		}
	}
	for _, f := range other.fences {
		if !f.isSignaled() {
			merged = append(merged, f)
		}
	}
	nameEnd := 0
	for nameEnd < 32 && buf[nameEnd] != 0 {
		nameEnd++
	}
	name := string(buf[:nameEnd])
	if name == "" {
		name = "virtio_gpu"
	}
	desc, err := newSyncFileFD(t, name, merged)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	num, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: true})
	if err != nil {
		return err
	}
	put32(buf[:], 36, uint32(num))
	if err := copyOutStruct(t, io, addr, buf[:], sizeSyncMergeData); err != nil {
		if removed := t.FDTable().Remove(t, num); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}
