package ntsync

import (
	"errors"
	"math"
	"sync"
	"sync/atomic"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type objectKind uint8

const (
	semaphore objectKind = iota
	mutex
	event
)

// objectFD retains its instance through the VFS reference count. Waits retain
// object FDs, so closing a descriptor during a wait does not destroy its object.
//
// Waiters exist only within an ioctl; Kernel.Pause interrupts and dequeues
// them before a save, so the queues and their hint are not saved.
//
// +stateify savable
type objectFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file     vfs.FileDescription
	instance *instanceFD
	kind     objectKind

	// State and anyWaiters are protected either by mu, or by allMu while
	// multiLocked is set. allWaiters is protected exclusively by allMu.
	mu          sync.Mutex `state:"nosave"`
	multiLocked bool
	allHint     atomic.Int32 `state:"nosave"`
	anyWaiters  waitQueue    `state:"nosave"`
	allWaiters  waitQueue    `state:"nosave"`
	count       uint32
	maximum     uint32
	owner       uint32
	abandoned   bool
	manual      bool
	signaled    bool
}

var _ vfs.FileDescriptionImpl = (*objectFD)(nil)

func (o *objectFD) Release(ctx context.Context) { o.instance.file.DecRef(ctx) }

// lock mirrors Linux's object/device lock handover: a multi-object operation
// marks ownership while holding mu, then accesses the state under allMu. Never
// wait for allMu while holding mu, which would invert the lock order.
func (o *objectFD) lock() {
	o.mu.Lock()
	if !o.multiLocked {
		return
	}
	o.mu.Unlock()
	o.instance.allMu.Lock()
	o.mu.Lock()
	// The preceding multi-object owner clears the flag before releasing allMu.
	// Keep mu across the handover so a new multi-object owner cannot pass us.
	if o.multiLocked {
		panic("ntsync multi-object ownership was not released")
	}
	o.instance.allMu.Unlock()
}

func (o *objectFD) lockForAll() {
	o.mu.Lock()
	o.multiLocked = true
	o.mu.Unlock()
}

func (o *objectFD) unlockForAll() {
	o.mu.Lock()
	o.multiLocked = false
	o.mu.Unlock()
}

// lockOperation upgrades only if a WAIT_ALL is registered on this object.
// The common single-object path never acquires an instance-wide lock.
func (o *objectFD) lockOperation() bool {
	o.lock()
	if o.allHint.Load() == 0 {
		return false
	}
	o.mu.Unlock()
	o.instance.allMu.Lock()
	o.lockForAll()
	return true
}

func (o *objectFD) unlockOperation(all bool) {
	if all {
		o.unlockForAll()
		o.instance.allMu.Unlock()
	} else {
		o.mu.Unlock()
	}
}

func (o *objectFD) ready(owner uint32) bool {
	switch o.kind {
	case semaphore:
		return o.count != 0
	case mutex:
		return (o.owner == 0 || o.owner == owner) && o.count < math.MaxUint32
	case event:
		return o.signaled
	default:
		panic("invalid ntsync object kind")
	}
}

func (o *objectFD) acquire(owner uint32) bool {
	switch o.kind {
	case semaphore:
		o.count--
	case mutex:
		abandoned := o.abandoned
		o.abandoned, o.owner = false, owner
		o.count++
		return abandoned
	case event:
		if !o.manual {
			o.signaled = false
		}
	default:
		panic("invalid ntsync object kind")
	}
	return false
}

func (o *objectFD) wakeAny() {
	for entry := o.anyWaiters.first; entry != nil; entry = entry.next {
		if (o.kind == semaphore && o.count == 0) ||
			(o.kind == event && !o.signaled) ||
			(o.kind == mutex && o.count == math.MaxUint32) {
			break
		}
		request := entry.request
		if o.ready(request.owner) && request.index.CompareAndSwap(-1, entry.index) {
			request.abandoned = o.acquire(request.owner)
			request.wake <- struct{}{}
		}
	}
}

func (o *objectFD) wakeAll() {
	for entry := o.allWaiters.first; entry != nil; entry = entry.next {
		entry.request.tryAll(o)
	}
}

func (o *objectFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	command, addr := args[1].Uint(), args[2].Pointer()
	var b ioctlBuffer
	var kind objectKind
	input, output, offset := 0, 0, 0
	switch command {
	case iocSemRelease:
		kind, input, output = semaphore, 4, 4
	case iocSemRead:
		kind, output = semaphore, 8
	case iocMutexUnlock:
		kind, input, output, offset = mutex, 8, 4, 4
	case iocMutexKill:
		kind, input = mutex, 4
	case iocMutexRead:
		kind, output = mutex, 8
	case iocEventSet, iocEventReset, iocEventPulse:
		kind, output = event, 4
	case iocEventRead:
		kind, output = event, 8
	default:
		return 0, linuxerr.ENOTTY
	}
	if input != 0 {
		if err := b.copyIn(ctx, io, addr, input); err != nil {
			return 0, err
		}
	}
	if kind != o.kind {
		return 0, linuxerr.EINVAL
	}
	if (command == iocMutexUnlock || command == iocMutexKill) && b.uint32(0) == 0 {
		return 0, linuxerr.EINVAL
	}
	all := o.lockOperation()
	err := o.operate(command, &b, all)
	o.unlockOperation(all)
	if err != nil && !errors.Is(err, linuxerr.EOWNERDEAD) {
		return 0, err
	}
	if output != 0 {
		if copyErr := b.copyOut(ctx, io, addr+hostarch.Addr(offset), offset, output); copyErr != nil {
			return 0, copyErr
		}
	}
	return 0, err
}

func (o *objectFD) operate(command uint32, b *ioctlBuffer, all bool) error {
	wake := false
	switch command {
	case iocSemRelease:
		previous := o.count
		if b.uint32(0) > o.maximum-o.count {
			return linuxerr.EOVERFLOW
		}
		o.count += b.uint32(0)
		b.put32(0, previous)
		wake = true
	case iocSemRead:
		b.put32(0, o.count)
		b.put32(4, o.maximum)
	case iocMutexUnlock:
		if o.owner != b.uint32(0) {
			return linuxerr.EPERM
		}
		b.put32(4, o.count)
		o.count--
		if o.count == 0 {
			o.owner = 0
		}
		wake = true
	case iocMutexKill:
		if o.owner != b.uint32(0) {
			return linuxerr.EPERM
		}
		o.owner, o.count, o.abandoned = 0, 0, true
		wake = true
	case iocMutexRead:
		b.put32(0, o.owner)
		b.put32(4, o.count)
		if o.abandoned {
			return linuxerr.EOWNERDEAD
		}
	case iocEventSet, iocEventReset, iocEventPulse:
		b.put32(0, 0)
		if o.signaled {
			b.put32(0, 1)
		}
		o.signaled = command != iocEventReset
		wake = o.signaled
	case iocEventRead:
		b.put32(0, 0)
		b.put32(4, 0)
		if o.manual {
			b.put32(0, 1)
		}
		if o.signaled {
			b.put32(4, 1)
		}
	default:
		panic("invalid ntsync operation")
	}
	if wake {
		if all {
			o.wakeAll()
		}
		o.wakeAny()
	}
	if command == iocEventPulse {
		o.signaled = false
	}
	return nil
}
