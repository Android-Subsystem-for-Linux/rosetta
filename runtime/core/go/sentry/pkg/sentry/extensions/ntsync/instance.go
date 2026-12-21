package ntsync

import (
	"math"
	"sync"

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
)

// instanceFD is the namespace associated with one open file description.
// allMu orders multi-object acquisition. Unrelated single-object operations
// use only objectFD.mu, as in Linux drivers/misc/ntsync.c.
//
// +stateify savable
type instanceFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file  vfs.FileDescription
	allMu sync.Mutex `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*instanceFD)(nil)

func (*instanceFD) Release(context.Context) {}

func (fd *instanceFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	command := args[1].Uint()
	switch command {
	case iocCreateSem, iocCreateMutex, iocCreateEvent, iocWaitAny, iocWaitAll:
	default:
		return 0, linuxerr.ENOTTY
	}
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		panic("ntsync ioctl requires a task context")
	}
	addr := args[2].Pointer()
	var b ioctlBuffer
	if command == iocWaitAny || command == iocWaitAll {
		if err := b.copyIn(ctx, io, addr, len(b)); err != nil {
			return 0, err
		}
		return 0, fd.wait(t, io, addr, &b, command == iocWaitAll)
	}
	if err := b.copyIn(ctx, io, addr, 8); err != nil {
		return 0, err
	}
	object := &objectFD{instance: fd}
	switch command {
	case iocCreateSem:
		if b.uint32(0) > b.uint32(4) {
			return 0, linuxerr.EINVAL
		}
		object.kind, object.count, object.maximum = semaphore, b.uint32(0), b.uint32(4)
	case iocCreateMutex:
		if (b.uint32(0) == 0) != (b.uint32(4) == 0) {
			return 0, linuxerr.EINVAL
		}
		object.kind, object.owner, object.count = mutex, b.uint32(0), b.uint32(4)
	case iocCreateEvent:
		object.kind, object.manual, object.signaled = event, b.uint32(0) != 0, b.uint32(4) != 0
	}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("ntsync")
	defer vd.DecRef(ctx)
	if err := object.file.Init(object, linux.O_RDWR, auth.CredentialsFromContext(ctx), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		UseDentryMetadata: true,
	}); err != nil {
		return 0, err
	}
	fd.file.IncRef()
	defer object.file.DecRef(ctx)
	number, err := t.NewFDFrom(0, &object.file, kernel.FDFlags{CloseOnExec: true})
	return uintptr(number), err
}

func (fd *instanceFD) wait(t *kernel.Task, io usermem.IO, addr hostarch.Addr, b *ioctlBuffer, all bool) error {
	count, owner, alert := b.uint32(16), b.uint32(28), b.uint32(32)
	if count > maxWaitCount || owner == 0 || b.uint32(36) != 0 || b.uint32(24)&^uint32(waitRealtime) != 0 {
		return linuxerr.EINVAL
	}
	var numbers [maxWaitCount * 4]byte
	if count != 0 {
		n, err := io.CopyIn(t, hostarch.Addr(b.uint64(8)), numbers[:int(count)*4], usermem.IOOpts{})
		if err != nil {
			return err
		}
		if n != int(count)*4 {
			return linuxerr.EFAULT
		}
	}
	total := int(count)
	if alert != 0 {
		total++
	}
	request := &waitRequest{instance: fd, owner: owner, count: int(count), all: all,
		entries: make([]waitEntry, total), wake: make(chan struct{}, 1)}
	request.index.Store(-1)
	defer request.releaseObjects(t)
	for i := range request.entries {
		number := alert
		if i < int(count) {
			number = hostarch.ByteOrder.Uint32(numbers[i*4 : i*4+4])
		}
		file := t.GetFile(int32(number))
		if file == nil {
			return linuxerr.EINVAL
		}
		object, ok := file.Impl().(*objectFD)
		if !ok || object.instance != fd {
			file.DecRef(t)
			return linuxerr.EINVAL
		}
		if all {
			for j := range i {
				if request.entries[j].object == object {
					file.DecRef(t)
					return linuxerr.EINVAL
				}
			}
		}
		request.entries[i] = waitEntry{object: object, request: request, index: int32(i)}
	}
	request.enqueue()
	var err error
	// Linux's ntsync_schedule also returns before creating a timer when the
	// queue already has a winner. dequeue still joins an in-flight signaler.
	if request.index.Load() < 0 {
		clock := t.Kernel().MonotonicClock()
		if b.uint32(24)&waitRealtime != 0 {
			clock = t.Kernel().RealtimeClock()
		}
		timeout := b.uint64(0)
		haveDeadline := timeout != math.MaxUint64
		var deadline ktime.Time
		if haveDeadline {
			if timeout > math.MaxInt64 {
				deadline = ktime.FromNanoseconds(math.MaxInt64)
			} else {
				deadline = ktime.FromNanoseconds(int64(timeout))
			}
		}
		err = t.BlockWithDeadlineFrom(request.wake, clock, haveDeadline, deadline)
	}
	// Removing every entry also waits for a winning signaler to finish changing
	// states. Acquisition takes precedence over a concurrent signal or timeout.
	request.dequeue()
	if index := request.index.Load(); index >= 0 {
		b.put32(20, uint32(index))
		if copyErr := b.copyOut(t, io, addr+20, 20, 4); copyErr != nil {
			return copyErr
		}
		if request.abandoned {
			return linuxerr.EOWNERDEAD
		}
		return nil
	}
	if err == nil {
		return linuxerr.ETIMEDOUT
	}
	return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
}
