//go:build linux || android

package virtgpu

import (
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/waiter"
)

// fenceHook serializes lazy Register/Unregister of a HostFence waiter entry
// outside the owning gemObject/drmSyncobj mutex so attach() and detach() can
// never reorder across concurrent waiter registration and pruning/teardown.
type fenceHook struct {
	fence      *hostdev.HostFence
	entry      waiter.Entry
	mu         sync.Mutex
	registered bool
	detached   bool
}

func (h *fenceHook) attach() {
	h.mu.Lock()
	if !h.detached && !h.registered {
		h.registered = true
		h.fence.Register(&h.entry)
	}
	h.mu.Unlock()
}

func (h *fenceHook) detach() {
	h.mu.Lock()
	h.detached = true
	if h.registered {
		h.registered = false
		h.fence.Unregister(&h.entry)
	}
	h.mu.Unlock()
	h.fence.DecRef()
}

func detachFenceHooks(hooks []*fenceHook) {
	for _, h := range hooks {
		h.detach()
	}
}

func attachFenceHooks(hooks []*fenceHook) {
	for _, h := range hooks {
		h.attach()
		h.fence.DecRef()
	}
}

type asgWakeChannel struct {
	fd       int
	rawQ     waiter.Queue
	rawEntry waiter.Entry
	wq       waiter.Queue
}

type asgWakeCB struct {
	ch *asgWakeChannel
}

// NotifyEvent runs under fdnotifier's locks and MUST NOT acquire gemObject.mu
// or call back into fdnotifier.
func (cb asgWakeCB) NotifyEvent(waiter.EventMask) {
	cb.ch.wq.Notify(waiter.ReadableEvents)
}

func newAsgWakeChannel(fd int) (*asgWakeChannel, error) {
	ch := &asgWakeChannel{fd: fd}
	ch.rawEntry.Init(asgWakeCB{ch: ch}, waiter.ReadableEvents)
	ch.rawQ.EventRegister(&ch.rawEntry)
	if err := fdnotifier.AddFD(int32(fd), &ch.rawQ); err != nil {
		ch.rawQ.EventUnregister(&ch.rawEntry)
		_ = unix.Close(fd)
		return nil, err
	}
	return ch, nil
}

func (ch *asgWakeChannel) close() {
	ch.rawQ.EventUnregister(&ch.rawEntry)
	fdnotifier.RemoveFD(int32(ch.fd))
	_ = unix.Close(ch.fd)
}

type gemKind uint8

const (
	gemKindVirtgpu gemKind = iota
	gemKindDumb
	gemKindExternal
)

// gemObject is one refcounted buffer shared across GEM handles, KMS
// framebuffers, exported PRIME dma-buf FDs, and active guest VMA mappings.
//
// +stateify savable
type gemObject struct {
	hostdev.MappableBase

	refs            atomic.Int32 `state:"nosave"`
	kind            gemKind
	resHandle       uint32
	size            uint64
	blobMem         uint32
	externalRelease func() `state:"nosave"`

	mu             sync.Mutex      `state:"nosave"`
	attachedFences []*fenceHook    `state:"nosave"`
	writeFences    []*fenceHook    `state:"nosave"`
	readFences     []*fenceHook    `state:"nosave"`
	wq             waiter.Queue    `state:"nosave"`
	wqWaiters      int             `state:"nosave"`
	asgWake        *asgWakeChannel `state:"nosave"`
}

var (
	_ memmap.Mappable        = (*gemObject)(nil)
	_ memmap.MappingIdentity = (*gemObject)(nil)
)

func (o *gemObject) IncRef()                         { o.incRef() }
func (o *gemObject) DecRef(context.Context)          { o.decRef() }
func (*gemObject) MappedName(context.Context) string { return "dmabuf" }
func (o *gemObject) InodeID() uint64                 { return uint64(o.resHandle) }

func newGemObject(resHandle uint32, size uint64, blobMem uint32, hostFD int, isDmaBuf bool) (*gemObject, error) {
	aligned, ok := hostdev.HostPageRoundUp(size)
	if !ok {
		_ = unix.Close(hostFD)
		return nil, linuxerr.EINVAL
	}
	obj := &gemObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
			Backing: hostdev.NewFDBacking(hostFD, size, isDmaBuf),
		},
		kind:      gemKindVirtgpu,
		resHandle: resHandle,
		size:      size,
		blobMem:   blobMem,
	}
	obj.refs.Store(1)
	return obj, nil
}

func newDumbGemObject(size uint64) (*gemObject, error) {
	aligned, ok := hostdev.HostPageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	backing, err := hostdev.CreateMemfdBacking("asl-kms-dumb", aligned)
	if err != nil {
		return nil, err
	}
	obj := &gemObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
			Backing: backing,
		},
		kind: gemKindDumb,
		size: aligned,
	}
	obj.refs.Store(1)
	return obj, nil
}

func newExternalGemObject(ext hostdev.ExternalDmaBuf) (*gemObject, error) {
	size := ext.ExternalSize()
	aligned, ok := hostdev.HostPageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	acquireFD, err := ext.DupAcquireFenceFD()
	if err != nil {
		return nil, err
	}
	var initFence *hostdev.HostFence
	if acquireFD >= 0 {
		initFence, err = hostdev.NewHostFence(acquireFD)
		if err != nil {
			return nil, err
		}
	}
	obj := &gemObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
		},
		kind:            gemKindExternal,
		resHandle:       ext.ExternalResHandle(),
		size:            size,
		externalRelease: ext.RetainBacking(),
	}
	obj.refs.Store(1)
	if initFence != nil {
		obj.importSyncFile([]*hostdev.HostFence{initFence}, true)
		initFence.DecRef()
	}
	return obj, nil
}

func (d *Device) newPooledExternalGemObject(
	key extImportKey,
	resHandle uint32,
	size, aligned uint64,
	releaseBacking func(),
) *gemObject {
	obj := &gemObject{
		MappableBase: hostdev.MappableBase{
			Aligned: aligned,
		},
		kind:      gemKindExternal,
		resHandle: resHandle,
		size:      size,
	}
	obj.refs.Store(1)
	obj.externalRelease = func() {
		d.extMu.Lock()
		if d.extImports[key] == obj {
			delete(d.extImports, key)
		}
		d.extMu.Unlock()
		if d.kms != nil {
			if host := d.kms.hostClient(); host != nil {
				_ = host.releaseExternalAhb(resHandle)
			}
		}
		if releaseBacking != nil {
			releaseBacking()
		}
	}
	d.extMu.Lock()
	if prev := d.extImports[key]; prev == nil || prev.refs.Load() <= 0 {
		d.extImports[key] = obj
	}
	d.extMu.Unlock()
	return obj
}

func (o *gemObject) incRef() {
	o.refs.Add(1)
}

func (o *gemObject) tryIncRef() bool {
	for {
		cur := o.refs.Load()
		if cur <= 0 {
			return false
		}
		if o.refs.CompareAndSwap(cur, cur+1) {
			return true
		}
	}
}

func (o *gemObject) decRef() {
	if o.refs.Add(-1) != 0 {
		return
	}
	o.mu.Lock()
	attached := o.attachedFences
	o.attachedFences = nil
	writes := o.writeFences
	o.writeFences = nil
	reads := o.readFences
	o.readFences = nil
	extRel := o.externalRelease
	o.externalRelease = nil
	asgWake := o.asgWake
	o.asgWake = nil
	o.mu.Unlock()
	if asgWake != nil {
		asgWake.close()
	}
	detachFenceHooks(attached)
	detachFenceHooks(writes)
	detachFenceHooks(reads)
	if o.Backing != nil {
		o.Backing.MappableRelease()
	}
	if extRel != nil {
		extRel()
	}
}

func (o *gemObject) attachAsgWake(wakeFD int) error {
	ch, err := newAsgWakeChannel(wakeFD)
	if err != nil {
		return err
	}
	o.mu.Lock()
	if o.asgWake != nil {
		o.mu.Unlock()
		ch.close()
		return linuxerr.EEXIST
	}
	o.asgWake = ch
	o.mu.Unlock()
	return nil
}

func (o *gemObject) waitAsgWake(t *kernel.Task, done <-chan struct{}, doneWQ *waiter.Queue) error {
	o.mu.Lock()
	ch := o.asgWake
	o.mu.Unlock()
	if ch == nil {
		return linuxerr.ENODEV
	}
	var drain [8]byte
	if _, err := unix.Read(ch.fd, drain[:]); err == nil {
		return nil
	} else if err != unix.EAGAIN && err != unix.EWOULDBLOCK && err != unix.EINTR {
		return err
	}
	waitCh := make(chan struct{}, 1)
	var wakeEntry waiter.Entry
	wakeEntry.Init(wakeChanNotify(waitCh), waiter.ReadableEvents)
	ch.wq.EventRegister(&wakeEntry)
	defer ch.wq.EventUnregister(&wakeEntry)
	if doneWQ != nil {
		var doneEntry waiter.Entry
		doneEntry.Init(wakeChanNotify(waitCh), waiter.ReadableEvents)
		doneWQ.EventRegister(&doneEntry)
		defer doneWQ.EventUnregister(&doneEntry)
	}
	for {
		if _, err := unix.Read(ch.fd, drain[:]); err == nil {
			return nil
		} else if err != unix.EAGAIN && err != unix.EWOULDBLOCK && err != unix.EINTR {
			return err
		}
		select {
		case <-done:
			return linuxerr.EIO
		default:
		}
		if err := t.Block(waitCh); err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
}

func (o *gemObject) addAttachedFence(f *hostdev.HostFence) {
	if f.IsSignaled() {
		return
	}
	f.IncRef()
	h := &fenceHook{fence: f}
	h.entry.Init(dmabufNotify{obj: o}, waiter.ReadableEvents)
	var dropped []*fenceHook
	o.mu.Lock()
	o.attachedFences, dropped = pruneHooks(o.attachedFences, dropped)
	o.attachedFences = append(o.attachedFences, h)
	needAttach := o.wqWaiters > 0
	if needAttach {
		h.fence.IncRef()
	}
	o.mu.Unlock()
	detachFenceHooks(dropped)
	if needAttach {
		h.attach()
		h.fence.DecRef()
	}
}

func (o *gemObject) waitAttached(t *kernel.Task, noWait bool) error {
	var pending []*hostdev.HostFence
	var dropped []*fenceHook
	o.mu.Lock()
	o.attachedFences, dropped = pruneHooks(o.attachedFences, dropped)
	for _, h := range o.attachedFences {
		h.fence.IncRef()
		pending = append(pending, h.fence)
	}
	o.mu.Unlock()
	detachFenceHooks(dropped)
	if len(pending) == 0 {
		return nil
	}
	if noWait {
		for _, f := range pending {
			f.DecRef()
		}
		return linuxerr.EBUSY
	}
	var waitErr error
	for _, f := range pending {
		if waitErr == nil && !f.IsSignaled() {
			waitErr = f.WaitTask(t)
		}
		f.DecRef()
	}
	if waitErr != nil {
		return waitErr
	}
	o.mu.Lock()
	o.attachedFences, dropped = pruneHooks(o.attachedFences, nil)
	o.mu.Unlock()
	detachFenceHooks(dropped)
	return nil
}

func (o *gemObject) registerDmabufWaiter(e *waiter.Entry) {
	o.wq.EventRegister(e)
	var toAttach []*fenceHook
	o.mu.Lock()
	o.wqWaiters++
	collect := func(hooks []*fenceHook) {
		for _, h := range hooks {
			h.fence.IncRef()
			toAttach = append(toAttach, h)
		}
	}
	collect(o.attachedFences)
	collect(o.writeFences)
	collect(o.readFences)
	o.mu.Unlock()
	attachFenceHooks(toAttach)
	if ready := o.dmabufReadiness(e.Mask()); ready != 0 {
		o.wq.Notify(ready)
	}
}

func (o *gemObject) unregisterDmabufWaiter(e *waiter.Entry) {
	o.wq.EventUnregister(e)
	o.mu.Lock()
	o.wqWaiters--
	o.mu.Unlock()
}

type dmabufNotify struct {
	obj *gemObject
}

func (cb dmabufNotify) NotifyEvent(waiter.EventMask) {
	mask := cb.obj.dmabufReadiness(waiter.ReadableEvents | waiter.WritableEvents)
	if mask != 0 {
		cb.obj.wq.Notify(mask)
	}
}

func (o *gemObject) importSyncFile(fences []*hostdev.HostFence, isWrite bool) {
	var added []*fenceHook
	var dropped []*fenceHook
	o.mu.Lock()
	o.writeFences, dropped = pruneHooks(o.writeFences, dropped)
	o.readFences, dropped = pruneHooks(o.readFences, dropped)
	needAttach := o.wqWaiters > 0
	for _, f := range fences {
		if f.IsSignaled() {
			continue
		}
		f.IncRef()
		h := &fenceHook{fence: f}
		h.entry.Init(dmabufNotify{obj: o}, waiter.ReadableEvents)
		if isWrite {
			o.writeFences = append(o.writeFences, h)
		} else {
			o.readFences = append(o.readFences, h)
		}
		if needAttach {
			h.fence.IncRef()
			added = append(added, h)
		}
	}
	o.mu.Unlock()
	detachFenceHooks(dropped)
	attachFenceHooks(added)
}

func (o *gemObject) snapshotFences(includeReads bool) []*hostdev.HostFence {
	o.mu.Lock()
	var out []*hostdev.HostFence
	var dropped []*fenceHook
	o.attachedFences, dropped = pruneHooks(o.attachedFences, dropped)
	for _, h := range o.attachedFences {
		h.fence.IncRef()
		out = append(out, h.fence)
	}
	for _, h := range o.writeFences {
		if !h.fence.IsSignaled() {
			h.fence.IncRef()
			out = append(out, h.fence)
		}
	}
	if includeReads {
		for _, h := range o.readFences {
			if !h.fence.IsSignaled() {
				h.fence.IncRef()
				out = append(out, h.fence)
			}
		}
	}
	o.mu.Unlock()
	detachFenceHooks(dropped)
	return out
}

// snapshotImplicitWriteFences returns refcounted references to all unsignaled
// write/execbuffer fences attached to o so KMS scanout waits for rendering or
// video decode even when userspace omits explicit IN_FENCE_FD.
func (o *gemObject) snapshotImplicitWriteFences() []*hostdev.HostFence {
	return o.snapshotFences(false)
}

func pruneHooks(hooks, dropped []*fenceHook) (kept, outDropped []*fenceHook) {
	kept = hooks[:0]
	for _, h := range hooks {
		if h.fence.IsSignaled() {
			dropped = append(dropped, h)
			continue
		}
		kept = append(kept, h)
	}
	return kept, dropped
}

func (o *gemObject) dmabufReadiness(mask waiter.EventMask) waiter.EventMask {
	o.mu.Lock()
	writeReady := true
	for _, h := range o.attachedFences {
		if !h.fence.IsSignaled() {
			writeReady = false
			break
		}
	}
	if writeReady {
		for _, h := range o.writeFences {
			if !h.fence.IsSignaled() {
				writeReady = false
				break
			}
		}
	}
	readReady := true
	if mask&waiter.WritableEvents != 0 && writeReady {
		for _, h := range o.readFences {
			if !h.fence.IsSignaled() {
				readReady = false
				break
			}
		}
	}
	o.mu.Unlock()

	var ready waiter.EventMask
	if writeReady {
		ready |= waiter.ReadableEvents
		if readReady {
			ready |= waiter.WritableEvents
		}
	}
	return ready & mask
}
