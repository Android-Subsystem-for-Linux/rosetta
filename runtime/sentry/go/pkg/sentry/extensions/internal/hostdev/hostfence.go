//go:build linux || android

package hostdev

import (
	"sync"
	"sync/atomic"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/waiter"
)

// mergedFenceWaitTimeout bounds how long an exported merged/completable fence
// eventfd bridge can wait for fences that never signal, preventing permanent
// goroutine and FD leaks.
const mergedFenceWaitTimeout = 30 * time.Second

// HostFence wraps one host eventfd or sync_file FD (or an asynchronously
// completed KMS present fence) and bridges its POLLIN readiness into gVisor
// waiter.Queues via fdnotifier.
type HostFence struct {
	refs      atomic.Int32
	signaled  atomic.Bool
	timestamp atomic.Int64

	mu         sync.Mutex
	hostFD     int
	arming     bool
	registered bool
	closed     bool
	watching   bool
	wantWatch  bool
	rawQueue   waiter.Queue
	rawEntry   waiter.Entry
	subQueue   waiter.Queue
}

// NewHostFence takes ownership of hostFD and wraps it as a refcounted HostFence.
// Registration with fdnotifier is deferred until a waiter calls Register/WaitTask
// so unwaited or already-signaled GPU fences incur zero epoll_ctl or fdnotifier lock overhead.
func NewHostFence(hostFD int) (*HostFence, error) {
	if hostFD < 0 {
		return nil, unix.EBADF
	}
	f := &HostFence{hostFD: hostFD}
	f.refs.Store(1)
	f.rawEntry.Init(fenceCallback{fence: f}, waiter.ReadableEvents)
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
// immediately; otherwise ownership of hostFD is adopted and fdnotifier is armed
// lazily only if a waiter has already registered (or registers later). Safe to
// call after all guest references drop.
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
	if f.closed || f.signaled.Load() || f.hostFD >= 0 {
		f.mu.Unlock()
		_ = unix.Close(hostFD)
		return
	}
	f.hostFD = hostFD
	needWatch := f.wantWatch && !f.watching && !f.arming
	f.mu.Unlock()

	if needWatch {
		f.ensureWatch()
		return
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
	registered := f.registered
	f.registered = false
	if f.watching {
		f.rawQueue.EventUnregister(&f.rawEntry)
		f.watching = false
	}
	f.mu.Unlock()
	if fd >= 0 {
		if registered {
			fdnotifier.RemoveFD(int32(fd))
		}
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
	if !f.tryIncRef() {
		return
	}
	defer f.DecRef()

	f.mu.Lock()
	f.wantWatch = true
	fd := f.hostFD
	if f.closed || f.signaled.Load() || fd < 0 || f.watching || f.arming {
		f.mu.Unlock()
		return
	}
	f.arming = true
	f.rawQueue.EventRegister(&f.rawEntry)
	f.watching = true
	f.mu.Unlock()

	err := fdnotifier.AddFD(int32(fd), &f.rawQueue)

	f.mu.Lock()
	f.arming = false
	if err != nil {
		if f.watching {
			f.rawQueue.EventUnregister(&f.rawEntry)
			f.watching = false
		}
		f.mu.Unlock()
		f.markSignaled()
		return
	}
	f.registered = true
	f.mu.Unlock()

	// Close the edge-triggered epoll window if fd signaled before AddFD.
	if f.IsSignaled() {
		f.markSignaled()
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

type mergedFenceState struct {
	mu         sync.Mutex
	efd        int
	remaining  atomic.Int32
	signaledCh chan struct{}
}

func (s *mergedFenceState) signal() {
	s.mu.Lock()
	if s.efd >= 0 {
		var one [8]byte
		one[0] = 1
		_, _ = unix.Write(s.efd, one[:])
	}
	s.mu.Unlock()
}

func (s *mergedFenceState) close() {
	s.mu.Lock()
	fd := s.efd
	s.efd = -1
	s.mu.Unlock()
	if fd >= 0 {
		_ = unix.Close(fd)
	}
}

type mergedFenceCallback struct {
	state *mergedFenceState
	fired *atomic.Bool
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT call back into fdnotifier.
func (cb *mergedFenceCallback) NotifyEvent(waiter.EventMask) {
	if !cb.fired.CompareAndSwap(false, true) {
		return
	}
	if cb.state.remaining.Add(-1) == 0 {
		cb.state.signal()
		select {
		case cb.state.signaledCh <- struct{}{}:
		default:
		}
	}
}

// ExportFencesHostFD returns a host pollable FD (sync_file or eventfd)
// representing the completion of all fences. When signaledFD is false and every
// fence is already signaled, it returns (-1, nil, nil). When cancel closes (or
// after mergedFenceWaitTimeout), any eventfd waiter goroutine wakes the eventfd
// and releases all fence references. The returned finish callback holds the
// exported FD alive until invoked after SCM_RIGHTS send completes or fails.
func ExportFencesHostFD(fences []*HostFence, signaledFD bool, cancel <-chan struct{}) (int, func(bool), error) {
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
		f := pending[0]
		if fd := f.HostFDValue(); fd >= 0 {
			f.IncRef()
			return fd, func(bool) { f.DecRef() }, nil
		}
		// Completable fence with no host FD yet: bridge via eventfd waiter.
		return exportMergedFences(pending, cancel)
	}
	return exportMergedFences(pending, cancel)
}

func exportMergedFences(pending []*HostFence, cancel <-chan struct{}) (int, func(bool), error) {
	efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		return -1, nil, err
	}
	sentCh := make(chan bool, 1)
	state := &mergedFenceState{
		efd:        efd,
		signaledCh: make(chan struct{}, 1),
	}
	state.remaining.Store(int32(len(pending)))
	hooks := make([]waiter.Entry, len(pending))
	fired := make([]atomic.Bool, len(pending))

	for i, f := range pending {
		f.IncRef()
		hooks[i].Init(&mergedFenceCallback{
			state: state,
			fired: &fired[i],
		}, waiter.ReadableEvents)
	}
	for i, f := range pending {
		f.Register(&hooks[i])
	}
	go func() {
		if sent := <-sentCh; sent {
			timer := time.NewTimer(mergedFenceWaitTimeout)
			select {
			case <-state.signaledCh:
			case <-cancel:
				state.signal()
			case <-timer.C:
				state.signal()
			}
			timer.Stop()
		}
		for i, f := range pending {
			f.Unregister(&hooks[i])
			f.DecRef()
		}
		state.close()
	}()
	return efd, func(sent bool) { sentCh <- sent }, nil
}
