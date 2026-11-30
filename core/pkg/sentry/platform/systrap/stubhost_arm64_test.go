//go:build arm64

package systrap

import (
	"errors"
	"runtime"
	"sync/atomic"
	"testing"
	"time"
	"unsafe"

	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/host"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/usage"
)

func TestLostBootstrapReplyDoesNotRecycleItsMessage(t *testing.T) {
	memory, err := (&hostedhost.Host{}).NewMemoryFile("unconfirmed-bootstrap-test")
	if err != nil {
		t.Fatal(err)
	}
	defer memory.Destroy()
	options := pgalloc.AllocOpts{Kind: usage.System, Dir: pgalloc.TopDown}
	message, err := memory.Allocate(uint64(syscallThreadMessageSize), options)
	if err != nil {
		t.Fatal(err)
	}
	// This test has no remote holder; release the retained allocation at cleanup.
	defer memory.DecRef(message)
	owner := &stubHost{}
	s := &subprocess{memoryFile: memory, syscallThread: &syscallThread{stackRange: message}}
	s.host = &stubSession{owner: owner, subprocess: s, bootstrapUnconfirmed: true}
	s.disposeHosted()
	platform := &Systrap{memoryFile: memory, stubHost: owner}
	platform.FinishHostedShutdown()
	if !owner.retainMemoryFile.Load() {
		t.Fatal("unconfirmed bootstrap allowed platform memory destruction")
	}
	replacement, err := memory.Allocate(uint64(syscallThreadMessageSize), options)
	if err != nil {
		t.Fatal(err)
	}
	defer memory.DecRef(replacement)
	if replacement.Start < message.End && message.Start < replacement.End {
		t.Fatalf("unconfirmed message %v reused by %v", message, replacement)
	}
}

func TestHostedSyscallUpstreamWire(t *testing.T) {
	s := &subprocess{}
	s.host = &stubSession{subprocess: s}
	thread := &syscallThread{subproc: s, sentryMessage: &syscallSentryMessage{}, stubMessage: &syscallStubMessage{}}
	for _, test := range []struct {
		name  string
		args  []arch.SyscallArgument
		reply int64
		err   error
	}{
		{"six arguments", []arch.SyscallArgument{{Value: 1}, {Value: 2}, {Value: 3}, {Value: 4}, {Value: 5}, {Value: 6}}, 123, nil},
		{"clear trailing arguments", []arch.SyscallArgument{{Value: 7}}, -int64(unix.EBADF), unix.EBADF},
		{"clear all arguments", nil, 0, nil},
	} {
		t.Run(test.name, func(t *testing.T) {
			previous := atomic.LoadUint32(&thread.sentryMessage.state)
			request := make(chan syscallSentryMessage, 1)
			go func() {
				for atomic.LoadUint32(&thread.sentryMessage.state) == previous {
					runtime.Gosched()
				}
				request <- *thread.sentryMessage
				atomic.StoreUint64(&thread.stubMessage.ret, uint64(test.reply))
				// The unchanged upstream protocol acknowledges by waking a waiter;
				// it does not increment the request sequence in the reply.
				for {
					woken, _, errno := unix.Syscall6(unix.SYS_FUTEX, uintptr(unsafe.Pointer(&thread.sentryMessage.state)), linux.FUTEX_WAKE, 1, 0, 0, 0)
					if errno != 0 || woken != 0 {
						return
					}
					runtime.Gosched()
				}
			}()
			value, err := thread.syscall(unix.SYS_MMAP, test.args...)
			if !errors.Is(err, test.err) || err == nil && value != uintptr(test.reply) {
				t.Fatalf("syscall returned (%d, %v), want (%d, %v)", value, err, test.reply, test.err)
			}
			got := <-request
			if got.state != previous+1 || got.sysno != unix.SYS_MMAP {
				t.Fatalf("unexpected request: %+v", got)
			}
			var want [6]uint64
			for index, arg := range test.args {
				want[index] = arg.Uint64()
			}
			if got.args != want {
				t.Fatalf("arguments = %v, want %v", got.args, want)
			}
		})
	}
}

func TestHostedSyscallDeathCancelsWait(t *testing.T) {
	for _, alreadyWaiting := range []bool{false, true} {
		t.Run(map[bool]string{false: "before wait", true: "during wait"}[alreadyWaiting], func(t *testing.T) {
			s := &subprocess{}
			s.host = &stubSession{subprocess: s}
			s.syscallThread = &syscallThread{subproc: s, sentryMessage: &syscallSentryMessage{state: 1}}
			message := s.syscallThread.sentryMessage
			if !alreadyWaiting {
				s.host.markDead()
			}
			done := make(chan error, 1)
			go func() { done <- s.host.waitSyscall(message, 1) }()
			if alreadyWaiting {
				// Exercise death after the waiter had an opportunity to enter
				// FUTEX_WAIT, as well as the deterministic pre-wait case above.
				time.Sleep(time.Millisecond)
				s.host.markDead()
			}
			select {
			case err := <-done:
				if !errors.Is(err, errDeadSubprocess) {
					t.Fatalf("wait returned %v, want %v", err, errDeadSubprocess)
				}
			case <-time.After(time.Second):
				t.Fatal("executor death did not cancel syscall wait")
			}
		})
	}
}

func TestStubHostIdleTargetCoversSerialForkExec(t *testing.T) {
	cases := []struct {
		peak int
		want int
	}{
		{peak: 0, want: 1},
		{peak: 1, want: 1},
		{peak: 2, want: 1},
		{peak: 3, want: 2}, // parent + forked child + execve overlap
		{peak: 4, want: 2},
		{peak: 5, want: 3},
		{peak: 6, want: 3},
		{peak: 7, want: 4},
		{peak: 16, want: 4},
	}
	for _, tc := range cases {
		h := &stubHost{peak: tc.peak}
		if got := h.idleTarget(); got != tc.want {
			t.Errorf("peak=%d: idleTarget() = %d, want %d", tc.peak, got, tc.want)
		}
	}
}

func TestHostedProcessNameFollowsRepresentativeAndReuse(t *testing.T) {
	h := &stubSession{desiredName: idleProcessName, nameWake: make(chan struct{}, 1)}
	s := &subprocess{host: h}
	s.RegisterProcessName(1, "bash")
	s.RegisterProcessName(2, "vfork-child")
	s.SetProcessName(2, "child")
	if h.desiredName != "bash" {
		t.Fatalf("shared child displaced parent: %q", h.desiredName)
	}
	s.SetProcessName(1, "shell")
	s.RegisterProcessName(1, "stale")
	if h.desiredName != "shell" || len(h.nameWake) != 1 {
		t.Fatalf("rename was lost or not coalesced: %q", h.desiredName)
	}
	s.RemoveProcessName(1)
	if h.desiredName != "child" {
		t.Fatalf("remaining group did not become representative: %q", h.desiredName)
	}
	s.RemoveProcessName(2)
	if h.desiredName != "child" {
		t.Fatal("cleaning changed the name before pool return")
	}
	h.resetProcessName()
	if h.desiredName != idleProcessName {
		t.Fatal("idle name not restored")
	}
	s.RegisterProcessName(3, "12345678901234567890")
	if h.desiredName != "123456789012345" {
		t.Fatalf("reused executor name = %q", h.desiredName)
	}
}
