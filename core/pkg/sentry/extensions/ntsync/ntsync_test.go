package ntsync

import (
	"math"
	"sync"
	"testing"
	"time"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/usermem"
)

type fixture struct{ instance instanceFD }

func (f *fixture) object(kind objectKind) *objectFD {
	return &objectFD{instance: &f.instance, kind: kind}
}

func (f *fixture) request(all bool, owner uint32, objects ...*objectFD) *waitRequest {
	q := &waitRequest{instance: &f.instance, all: all, owner: owner, count: len(objects),
		entries: make([]waitEntry, len(objects)), wake: make(chan struct{}, 1)}
	q.index.Store(-1)
	for i, object := range objects {
		q.entries[i] = waitEntry{object: object, request: q, index: int32(i)}
	}
	return q
}

func (f *fixture) invoke(object *objectFD, command uint32, data []byte) error {
	args := arch.SyscallArguments{}
	args[1].Value = uintptr(command)
	_, err := object.Ioctl(context.Background(), &usermem.BytesIO{Bytes: data}, 0, args)
	return err
}

func (f *fixture) operate(t *testing.T, object *objectFD, command, value uint32) {
	t.Helper()
	var b ioctlBuffer
	b.put32(0, value)
	all := object.lockOperation()
	err := object.operate(command, &b, all)
	object.unlockOperation(all)
	if err != nil {
		t.Errorf("command %#x: %v", command, err)
	}
}

func (*fixture) completed(t *testing.T, q *waitRequest, index int32) {
	t.Helper()
	select {
	case <-q.wake:
	case <-time.After(5 * time.Second):
		t.Fatal("wait did not complete")
	}
	q.dequeue()
	if got := q.index.Load(); got != index {
		t.Fatalf("index=%d want=%d", got, index)
	}
}

func TestWaitAllDoesNotPartiallyAcquire(t *testing.T) {
	f := &fixture{}
	sem, ev, m := f.object(semaphore), f.object(event), f.object(mutex)
	sem.count, sem.maximum = 1, 1
	m.owner, m.count = 7, 2
	q := f.request(true, 7, sem, ev, m)
	q.enqueue()
	if q.index.Load() != -1 || sem.count != 1 || m.count != 2 {
		t.Fatal("partial acquisition")
	}
	f.operate(t, ev, iocEventSet, 0)
	f.completed(t, q, 0)
	if sem.count != 0 || ev.signaled || m.owner != 7 || m.count != 3 {
		t.Fatal("incorrect atomic acquisition")
	}
	if sem.allHint.Load() != 0 || ev.allWaiters.first != nil {
		t.Fatal("wait registrations leaked")
	}
}

func TestPulseCommitsAcquisitionBeforeReset(t *testing.T) {
	for _, manual := range []bool{false, true} {
		t.Run(map[bool]string{false: "auto", true: "manual"}[manual], func(t *testing.T) {
			f := &fixture{}
			ev := f.object(event)
			ev.manual = manual
			first, second := f.request(false, 1, ev), f.request(false, 2, ev)
			first.enqueue()
			second.enqueue()
			f.operate(t, ev, iocEventPulse, 0)
			if ev.signaled {
				t.Fatal("pulse left event signaled")
			}
			f.completed(t, first, 0)
			if manual {
				f.completed(t, second, 0)
			} else {
				if second.index.Load() != -1 {
					t.Fatal("auto pulse woke multiple waiters")
				}
				second.dequeue()
			}
		})
	}
}

func TestWaitAllPrecedesAnyAndAlert(t *testing.T) {
	f := &fixture{}
	sem, ev := f.object(semaphore), f.object(event)
	sem.count, sem.maximum = 1, 1
	any := f.request(false, 2, ev)
	any.enqueue()
	all := f.request(true, 1, sem, ev)
	all.enqueue()
	f.operate(t, ev, iocEventPulse, 0)
	f.completed(t, all, 0)
	if any.index.Load() != -1 {
		t.Fatal("WAIT_ANY consumed WAIT_ALL signal")
	}
	any.dequeue()
	sem.count, ev.signaled = 1, true
	alert := f.object(event)
	alert.signaled = true
	q := f.request(true, 1, sem, ev, alert)
	q.count = 2
	q.enqueue()
	f.completed(t, q, 0)
	if !alert.signaled {
		t.Fatal("alert consumed before normal objects")
	}
}

func TestAbandonedMutexAcquiredWithWholeSet(t *testing.T) {
	f := &fixture{}
	m, sem := f.object(mutex), f.object(semaphore)
	m.owner, m.count = 9, 1
	f.operate(t, m, iocMutexKill, 9)
	q := f.request(true, 3, m, sem)
	q.enqueue()
	if !m.abandoned || m.owner != 0 {
		t.Fatal("abandonment consumed by incomplete wait")
	}
	sem.maximum = 1
	f.operate(t, sem, iocSemRelease, 1)
	f.completed(t, q, 0)
	if !q.abandoned || m.abandoned || m.owner != 3 || m.count != 1 {
		t.Fatal("lost abandoned acquisition")
	}
}

func TestDuplicateAnyUsesLowestIndex(t *testing.T) {
	f := &fixture{}
	ev := f.object(event)
	ev.signaled = true
	q := f.request(false, 1, ev, ev, ev)
	q.enqueue()
	f.completed(t, q, 0)
	if ev.signaled || ev.anyWaiters.first != nil {
		t.Fatal("duplicate wait leaked or acquired twice")
	}
}

func TestIoctlCopyFaultAndTypeErrors(t *testing.T) {
	f := &fixture{}
	ev := f.object(event)
	if err := f.invoke(ev, iocEventSet, nil); err != linuxerr.EFAULT {
		t.Fatalf("set fault: %v", err)
	}
	if !ev.signaled {
		t.Fatal("copy-out fault rolled back committed state")
	}
	if err := f.invoke(ev, iocSemRelease, nil); err != linuxerr.EFAULT {
		t.Fatalf("input copy must precede type check: %v", err)
	}
	if err := f.invoke(ev, iocSemRead, nil); err != linuxerr.EINVAL {
		t.Fatalf("read type check must precede output copy: %v", err)
	}
	if err := f.invoke(ev, 0, nil); err != linuxerr.ENOTTY {
		t.Fatalf("unknown ioctl: %v", err)
	}
	sem := f.object(semaphore)
	sem.count, sem.maximum = math.MaxUint32, math.MaxUint32
	data := make([]byte, 4)
	hostarch.ByteOrder.PutUint32(data, 1)
	if err := f.invoke(sem, iocSemRelease, data); err != linuxerr.EOVERFLOW || sem.count != math.MaxUint32 {
		t.Fatal("semaphore overflow changed state")
	}
	m := f.object(mutex)
	m.abandoned = true
	if err := f.invoke(m, iocMutexRead, make([]byte, 8)); err != linuxerr.EOWNERDEAD {
		t.Fatalf("abandoned read: %v", err)
	}
	if err := f.invoke(m, iocMutexRead, make([]byte, 4)); err != linuxerr.EFAULT {
		t.Fatalf("copy fault must supersede owner death: %v", err)
	}
}

func TestContendedMutexKeepsOneOwner(t *testing.T) {
	f := &fixture{}
	m := f.object(mutex)
	const threads, iterations = 4, 2000
	counter := 0
	var workers sync.WaitGroup
	for owner := uint32(1); owner <= threads; owner++ {
		workers.Go(func() {
			for range iterations {
				q := f.request(false, owner, m)
				q.enqueue()
				select {
				case <-q.wake:
				case <-time.After(10 * time.Second):
					t.Error("mutex wait deadlocked")
					q.dequeue()
					return
				}
				q.dequeue()
				counter++
				f.operate(t, m, iocMutexUnlock, owner)
			}
		})
	}
	workers.Wait()
	if counter != threads*iterations || m.owner != 0 || m.count != 0 || m.anyWaiters.first != nil {
		t.Fatalf("counter=%d owner=%d count=%d", counter, m.owner, m.count)
	}
}

func TestWaitAllAndAnyRaceOneSemaphoreToken(t *testing.T) {
	f := &fixture{}
	for range 500 {
		first, second := f.object(semaphore), f.object(semaphore)
		first.maximum, second.maximum = 1, 1
		all, any := f.request(true, 1, first, second), f.request(false, 2, first, second)
		all.enqueue()
		any.enqueue()
		var signalers sync.WaitGroup
		signalers.Go(func() { f.operate(t, first, iocSemRelease, 1) })
		signalers.Go(func() { f.operate(t, second, iocSemRelease, 1) })
		signalers.Wait()
		all.dequeue()
		any.dequeue()
		consumed := 0
		if all.index.Load() >= 0 {
			consumed += 2
		}
		if any.index.Load() >= 0 {
			consumed++
		}
		if consumed+int(first.count)+int(second.count) != 2 {
			t.Fatal("tokens lost or acquired twice")
		}
	}
}

func TestCancelRaceDoesNotLeaveWaiters(t *testing.T) {
	f := &fixture{}
	for range 500 {
		ev := f.object(event)
		q := f.request(false, 1, ev)
		q.enqueue()
		var racers sync.WaitGroup
		racers.Go(func() { f.operate(t, ev, iocEventSet, 0) })
		racers.Go(q.dequeue)
		racers.Wait()
		if ev.anyWaiters.first != nil || ev.anyWaiters.last != nil {
			t.Fatal("cancel left a waiter")
		}
		if (q.index.Load() == 0) == ev.signaled {
			t.Fatal("cancel race lost or duplicated a signal")
		}
	}
}
