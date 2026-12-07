//go:build android && arm64

package host

import (
	"context"
	"errors"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/control"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

type retirementProxy struct {
	proxy.AddressSpaceProxy
	wait  func() error
	ready []byte
}

func (p *retirementProxy) DetachAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error { return p.wait() })
}
func (p *retirementProxy) Ready() []byte { return p.ready }
func (p *retirementProxy) ID() string    { return "original-executor" }

type bootstrapProxy struct {
	proxy.ProcessHost
	spawn func(int64) (proxy.AddressSpaceProxy, error)
}

func (p *bootstrapProxy) SpawnAddressSpaceAsync(_ []byte, _, _, killFD int64, cb proxy.AddressSpaceCompletion) goasync.CancelHandle {
	return goasync.Run(cb.Resolve, cb.Reject, func(context.Context) (proxy.AddressSpaceProxy, error) {
		return p.spawn(killFD)
	})
}

func TestBootstrapErrorDistinguishesUnconfirmedHolder(t *testing.T) {
	for _, unknown := range []bool{false, true} {
		t.Run(map[bool]string{false: "confirmed cleanup", true: "lost spawn reply"}[unknown], func(t *testing.T) {
			injected := errors.New("spawn reply lost")
			waited := false
			host := New(&bootstrapProxy{spawn: func(killFD int64) (proxy.AddressSpaceProxy, error) {
				receiver, err := unix.Dup(int(killFD))
				if err != nil {
					return nil, err
				}
				t.Cleanup(func() { _ = unix.Close(receiver) })
				if unknown {
					return nil, injected
				}
				return &retirementProxy{ready: []byte{0xff}, wait: func() error {
					if n, err := unix.Read(receiver, make([]byte, 1)); n != 0 || err != nil {
						t.Errorf("bootstrap cleanup did not revoke kill writer: n=%d err=%v", n, err)
					}
					waited = true
					return nil
				}}, nil
			}}, nil)
			memory, err := host.NewMemoryFile("bootstrap-error-test")
			if err != nil {
				t.Fatal(err)
			}
			defer memory.Destroy()
			attachment, err := host.Attach(context.Background(), &hostedpb.ExecutorBootstrap{}, memory)
			if attachment != nil || err == nil {
				t.Fatalf("failed bootstrap returned (%v, %v)", attachment, err)
			}
			if errors.Is(err, ErrUnconfirmedBootstrap) != unknown || waited == unknown {
				t.Fatalf("bootstrap ownership: err=%v waited=%t unknown=%t", err, waited, unknown)
			}
			if unknown && !strings.Contains(err.Error(), injected.Error()) {
				t.Fatalf("lost original spawn error: %v", err)
			}
		})
	}
}

func TestRetirementRevokesBeforeWaitingForBinderDeath(t *testing.T) {
	for _, deathErr := range []error{nil, errors.New("death not confirmed")} {
		t.Run(map[bool]string{false: "confirmed", true: "failed"}[deathErr != nil], func(t *testing.T) {
			kill := &signalPipe{}
			if err := kill.init(); err != nil {
				t.Fatal(err)
			}
			defer kill.close()
			receiver, err := unix.Dup(kill.read)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = unix.Close(receiver) }()
			_ = unix.Close(kill.read)
			kill.read = -1
			entered, died := make(chan struct{}), make(chan struct{})
			var calls atomic.Int32
			attachment := &Attachment{control: &control.Client{}, kill: kill,
				proxy: &retirementProxy{wait: func() error {
					calls.Add(1)
					if n, err := unix.Read(receiver, make([]byte, 1)); n != 0 || err != nil {
						t.Errorf("kill writer was not revoked before waiting: n=%d err=%v", n, err)
					}
					close(entered)
					<-died
					return deathErr
				}}}
			finished := make(chan error, 4)
			for range cap(finished) {
				go func() { finished <- attachment.Close() }()
			}
			<-entered
			if err := attachment.Kill(); err != unix.ESRCH {
				t.Errorf("retired kill endpoint: %v", err)
			}
			select {
			case <-attachment.Done():
			default:
				t.Error("transport was not cancelled")
			}
			select {
			case err := <-finished:
				t.Errorf("transport closure released a death waiter: %v", err)
			default:
			}
			close(died)
			for range cap(finished) {
				err := <-finished
				if (err == nil) != (deathErr == nil) || (err != nil && err.Error() != deathErr.Error()) {
					t.Errorf("retirement returned %v, want %v", err, deathErr)
				}
			}
			if calls.Load() != 1 {
				t.Errorf("death observed %d times", calls.Load())
			}
		})
	}
}

func TestSignalPipeCoalescesAndRecovers(t *testing.T) {
	pipe := &signalPipe{}
	if err := pipe.init(); err != nil {
		t.Fatal(err)
	}
	defer pipe.close()
	capacity, err := unix.FcntlInt(uintptr(pipe.read), unix.F_GETPIPE_SZ, 0)
	if err != nil {
		t.Fatal(err)
	}
	for range capacity + 100 {
		if err := pipe.send(); err != nil {
			t.Fatal(err)
		}
	}
	buffer := make([]byte, capacity)
	if n, err := unix.Read(pipe.read, buffer); err != nil || n != capacity {
		t.Fatalf("drain full pipe: n=%d err=%v capacity=%d", n, err, capacity)
	}
	for range 1000 {
		if err := pipe.send(); err != nil {
			t.Fatal(err)
		}
		if n, err := unix.Read(pipe.read, buffer); err != nil || n != 1 {
			t.Fatalf("notification after full pipe: n=%d err=%v", n, err)
		}
	}
	if err := unix.Close(pipe.read); err != nil {
		t.Fatal(err)
	}
	pipe.read = -1
	if err := pipe.send(); err != unix.ESRCH {
		t.Fatalf("closed receiver: %v", err)
	}
}

func TestSignalPipeConcurrentClose(t *testing.T) {
	interrupt, kill := &signalPipe{}, &signalPipe{}
	if err := interrupt.init(); err != nil {
		t.Fatal(err)
	}
	defer interrupt.close()
	if err := kill.init(); err != nil {
		t.Fatal(err)
	}
	defer kill.close()
	attachment := &Attachment{control: &control.Client{}, kill: kill,
		interrupts: map[uint64]*signalPipe{1: interrupt}}
	var workers sync.WaitGroup
	start := make(chan struct{})
	for range 8 {
		workers.Go(func() {
			<-start
			for range 1000 {
				if err := attachment.Interrupt(1); err != nil && err != unix.ESRCH {
					t.Errorf("concurrent notification: %v", err)
					return
				}
			}
		})
	}
	close(start)
	attachment.Revoke()
	workers.Wait()
	replacement := &signalPipe{}
	if err := replacement.init(); err != nil {
		t.Fatal(err)
	}
	defer replacement.close()
	if err := attachment.Interrupt(1); err != unix.ESRCH {
		t.Fatalf("retired interrupt: %v", err)
	}
	if err := attachment.Kill(); err != unix.ESRCH {
		t.Fatalf("retired kill: %v", err)
	}
	if _, err := unix.Read(replacement.read, make([]byte, 1)); err != unix.EAGAIN {
		t.Fatalf("retired attachment touched a replacement FD: %v", err)
	}
}
