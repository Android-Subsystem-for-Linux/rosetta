//go:build linux || android

package virtgpu

import (
	"testing"
	"time"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/waiter"
)

func newTestEventFence(t *testing.T) (int, *hostdev.HostFence) {
	t.Helper()
	efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("eventfd: %v", err)
	}
	f, err := hostdev.NewHostFence(efd)
	if err != nil {
		t.Fatalf("NewHostFence: %v", err)
	}
	return efd, f
}

func signalTestEventFD(t *testing.T, fd int) {
	t.Helper()
	var one [8]byte
	one[0] = 1
	if _, err := unix.Write(fd, one[:]); err != nil {
		t.Fatalf("write eventfd %d: %v", fd, err)
	}
}

func TestGemObjectLazyFenceHooking(t *testing.T) {
	obj := &gemObject{}
	obj.refs.Store(1)
	defer obj.decRef()

	efd, f := newTestEventFence(t)
	defer f.DecRef()

	// Attaching a BO fence with no dmabuf pollers must NOT arm fdnotifier.
	obj.addAttachedFence(f)
	if fdnotifier.HasFD(int32(efd)) {
		t.Fatalf("addAttachedFence eagerly registered fd %d without waiters", efd)
	}
	if obj.dmabufReadiness(waiter.ReadableEvents) != 0 {
		t.Fatal("unsignaled attached fence reported dmabuf readable")
	}

	// Registering a dmabuf waiter lazily arms fdnotifier and wakes when signaled.
	e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	obj.registerDmabufWaiter(&e)
	defer obj.unregisterDmabufWaiter(&e)
	if !fdnotifier.HasFD(int32(efd)) {
		t.Fatalf("registerDmabufWaiter did not lazily arm fd %d", efd)
	}
	signalTestEventFD(t, efd)
	select {
	case <-ch:
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for gemObject dmabuf fence notification")
	}

	// Adding a second fence while a waiter is active must arm immediately.
	efd2, f2 := newTestEventFence(t)
	defer f2.DecRef()
	obj.addAttachedFence(f2)
	if !fdnotifier.HasFD(int32(efd2)) {
		t.Fatalf("addAttachedFence did not arm fd %d while waiter active", efd2)
	}
	signalTestEventFD(t, efd2)
	select {
	case <-ch:
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for second gemObject fence notification")
	}
}

func TestDrmSyncobjLazyFenceHooking(t *testing.T) {
	var page [16]byte
	s := &drmSyncobj{
		matPtr:    (*uint64)(unsafe.Pointer(&page[0])),
		sigPtr:    (*uint64)(unsafe.Pointer(&page[8])),
		carrierFD: -1,
		notifyFD:  -1,
	}
	s.userRefs.Store(1)
	s.refs.Store(1)
	defer s.decRef(nil)

	// Attach timeline point 1 without waiters: must NOT register in fdnotifier.
	efd1, f1 := newTestEventFence(t)
	defer f1.DecRef()
	f1.IncRef()
	s.mu.Lock()
	oldFences, newHooks, droppedHooks := s.setTimelinePointLocked(1, []*hostdev.HostFence{f1})
	s.mu.Unlock()
	if len(oldFences) != 0 || len(newHooks) != 0 || len(droppedHooks) != 0 {
		t.Fatalf("unexpected hooks without waiters: old=%d new=%d dropped=%d", len(oldFences), len(newHooks), len(droppedHooks))
	}
	if fdnotifier.HasFD(int32(efd1)) {
		t.Fatalf("setTimelinePointLocked eagerly armed fd %d without waiters", efd1)
	}

	// Registering a waiter lazily hooks point 1 and wakes on async signal.
	e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	s.registerWaiter(&e)
	defer s.unregisterWaiter(&e)
	if !fdnotifier.HasFD(int32(efd1)) {
		t.Fatalf("registerWaiter did not lazily arm fd %d", efd1)
	}
	signalTestEventFD(t, efd1)
	select {
	case <-ch:
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for syncobj point 1 signal")
	}

	// Submitting point 2 while a waiter is active (WAIT_FOR_SUBMIT) arms immediately.
	efd2, f2 := newTestEventFence(t)
	defer f2.DecRef()
	f2.IncRef()
	s.mu.Lock()
	_, newHooks, droppedHooks = s.setTimelinePointLocked(2, []*hostdev.HostFence{f2})
	s.mu.Unlock()
	detachFenceHooks(droppedHooks)
	attachFenceHooks(newHooks)
	if !fdnotifier.HasFD(int32(efd2)) {
		t.Fatalf("setTimelinePointLocked did not arm fd %d while waiter active", efd2)
	}
	signalTestEventFD(t, efd2)
	select {
	case <-ch:
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for syncobj point 2 signal")
	}
}
