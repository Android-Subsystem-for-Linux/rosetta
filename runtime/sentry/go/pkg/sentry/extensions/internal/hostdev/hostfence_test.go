//go:build linux || android

package hostdev

import (
	"sync"
	"testing"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/waiter"
)

func signalEventFD(t *testing.T, fd int) {
	t.Helper()
	var one [8]byte
	one[0] = 1
	if _, err := unix.Write(fd, one[:]); err != nil {
		t.Fatalf("write eventfd %d: %v", fd, err)
	}
}

func TestHostFenceLazyRegistrationAndCleanup(t *testing.T) {
	if _, err := NewHostFence(-1); err != unix.EBADF {
		t.Fatalf("NewHostFence(-1) err = %v, want EBADF", err)
	}

	// Unwaited fence: never enters fdnotifier even across IsSignaled() and DecRef().
	efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("eventfd: %v", err)
	}
	f, err := NewHostFence(efd)
	if err != nil {
		t.Fatalf("NewHostFence: %v", err)
	}
	if fdnotifier.HasFD(int32(efd)) {
		t.Fatalf("NewHostFence eagerly registered fd %d in fdnotifier", efd)
	}
	if f.IsSignaled() {
		t.Fatal("unsignaled eventfd reported signaled")
	}
	if fdnotifier.HasFD(int32(efd)) {
		t.Fatalf("IsSignaled eagerly registered fd %d in fdnotifier", efd)
	}
	signalEventFD(t, efd)
	if !f.IsSignaled() {
		t.Fatal("signaled eventfd reported unsignaled")
	}
	// Register on an already-signaled fence must notify immediately without arming fdnotifier.
	e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	f.Register(&e)
	defer f.Unregister(&e)
	select {
	case <-ch:
	default:
		t.Fatal("Register on signaled fence did not notify immediately")
	}
	if fdnotifier.HasFD(int32(efd)) {
		t.Fatalf("Register on already-signaled fence registered fd %d", efd)
	}
	f.DecRef()
	if fdnotifier.HasFD(int32(efd)) {
		t.Fatalf("fd %d remained in fdnotifier after DecRef", efd)
	}
}

func TestHostFenceAsyncWatchAndCompletableRace(t *testing.T) {
	// 1. Register on an unsignaled fence arms fdnotifier lazily and wakes on signal.
	efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("eventfd: %v", err)
	}
	f, err := NewHostFence(efd)
	if err != nil {
		t.Fatalf("NewHostFence: %v", err)
	}
	e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	f.Register(&e)
	if !fdnotifier.HasFD(int32(efd)) {
		t.Fatalf("Register did not lazily register fd %d in fdnotifier", efd)
	}
	signalEventFD(t, efd)
	select {
	case <-ch:
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for async HostFence notification")
	}
	f.Unregister(&e)
	f.DecRef()
	if fdnotifier.HasFD(int32(efd)) {
		t.Fatalf("fd %d leaked in fdnotifier after DecRef", efd)
	}

	// 2. Completable fence: Complete without waiters skips fdnotifier.
	efd2, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("eventfd: %v", err)
	}
	cf := NewCompletableFence()
	cf.Complete(efd2)
	if fdnotifier.HasFD(int32(efd2)) {
		t.Fatalf("Complete without waiters eagerly registered fd %d", efd2)
	}
	cf.DecRef()

	// 3. Completable fence: concurrent Register + Complete + signal never panics or misses wakeup.
	for range 32 {
		fd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
		if err != nil {
			t.Fatalf("eventfd: %v", err)
		}
		cf := NewCompletableFence()
		entry, notifyCh := waiter.NewChannelEntry(waiter.ReadableEvents)
		var wg sync.WaitGroup
		wg.Add(2)
		go func() {
			defer wg.Done()
			cf.Register(&entry)
		}()
		go func() {
			defer wg.Done()
			cf.Complete(fd)
			var one [8]byte
			one[0] = 1
			_, _ = unix.Write(fd, one[:])
		}()
		wg.Wait()
		select {
		case <-notifyCh:
		case <-time.After(time.Second):
			t.Fatal("missed wakeup under concurrent Register + Complete")
		}
		cf.Unregister(&entry)
		cf.DecRef()
		if fdnotifier.HasFD(int32(fd)) {
			t.Fatalf("fd %d leaked in fdnotifier after stress round", fd)
		}
	}
}
