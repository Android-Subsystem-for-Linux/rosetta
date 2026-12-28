//go:build android && arm64

package host

import (
	"context"
	"errors"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

type retirementEmployee struct {
	proxy.SpawnedExecutor
	wait  func() error
	abort func() error
}

func (e *retirementEmployee) Detach(context.Context) error { return e.wait() }
func (e *retirementEmployee) Abort(context.Context) error {
	if e.abort != nil {
		return e.abort()
	}
	return e.wait()
}
func (e *retirementEmployee) ID() string        { return "original-executor" }
func (e *retirementEmployee) TakeBinder() int64 { return 0 }

type fakeTransport struct {
	attach       func(config []byte, memoryFD, killFD int) ([]byte, int, int, error)
	createThread func(threadID uint32, interruptFD int) (int32, error)
	filesUpdated func(update []byte, fds []int) (uint64, error)
	closed       atomic.Bool
	cancelOnce   sync.Once
	done         chan struct{}
}

func newFakeTransport() *fakeTransport {
	return &fakeTransport{
		done: make(chan struct{}),
	}
}

func (t *fakeTransport) Attach(config []byte, memoryFD, killFD int) ([]byte, int, int, error) {
	return t.attach(config, memoryFD, killFD)
}
func (t *fakeTransport) CreateThread(id uint32, fd int) (int32, error) {
	if t.createThread != nil {
		return t.createThread(id, fd)
	}
	return 0, errors.New("unused")
}
func (t *fakeTransport) FilesUpdated(update []byte, fds []int) (uint64, error) {
	if t.filesUpdated != nil {
		return t.filesUpdated(update, fds)
	}
	return 0, errors.New("unused")
}
func (t *fakeTransport) SetProcessName([]byte) error  { return nil }
func (t *fakeTransport) SetProcessPriority(int) error { return nil }
func (t *fakeTransport) Done() <-chan struct{}        { return t.done }
func (t *fakeTransport) Cancel()                      { t.cancelOnce.Do(func() { close(t.done) }) }
func (t *fakeTransport) Close() {
	t.Cancel()
	t.closed.Store(true)
}

type bootstrapProxy struct {
	proxy.ProcessHost
	spawn func(int64) (proxy.SpawnedExecutor, error)
}

func (p *bootstrapProxy) SpawnExecutor(_ context.Context, nativeThreads int64) (proxy.SpawnedExecutor, error) {
	return p.spawn(nativeThreads)
}

func TestBootstrapErrorConfirmsCleanupAfterSpawn(t *testing.T) {
	validReady, err := proto.Marshal(&hostedpb.ExecutorReady{
		Capacity: hosted.ProtocolAlign, Pid: 100, SyscallTid: 101,
	})
	if err != nil {
		t.Fatal(err)
	}
	tests := []struct {
		name           string
		spawnErr       error
		openErr        error
		attachErr      error
		readyBytes     []byte
		missingProcFDs bool
		wantAbort      bool
		wantDetach     bool
		wantClosedT    bool
	}{
		{
			name:     "spawn failure needs no detach or abort",
			spawnErr: errors.New("spawn failed"),
		},
		{
			name:      "openTransport failure aborts without transport",
			openErr:   errors.New("open binder failed"),
			wantAbort: true,
		},
		{
			name:        "transport attach failure revokes, closes transport, and aborts",
			attachErr:   errors.New("attach rejected before kill pipe armed"),
			wantAbort:   true,
			wantClosedT: true,
		},
		{
			name:        "ready unmarshal failure after attach revokes, closes transport, and detaches",
			readyBytes:  []byte{0xff},
			wantDetach:  true,
			wantClosedT: true,
		},
		{
			name:           "missing procfs FD after attach revokes, closes transport, and detaches",
			readyBytes:     validReady,
			missingProcFDs: true,
			wantDetach:     true,
			wantClosedT:    true,
		},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			var detached, aborted bool
			receiver := -1
			transport := newFakeTransport()
			transport.attach = func(_ []byte, _, killFD int) ([]byte, int, int, error) {
				if tc.attachErr != nil {
					return nil, -1, -1, tc.attachErr
				}
				var err error
				receiver, err = unix.Dup(killFD)
				if err != nil {
					return nil, -1, -1, err
				}
				t.Cleanup(func() { _ = unix.Close(receiver) })
				if tc.missingProcFDs {
					return tc.readyBytes, -1, -1, nil
				}
				fdDir, limitsFD := openSelfProcfs(t)
				return tc.readyBytes, fdDir, limitsFD, nil
			}
			checkCleanup := func() {
				if tc.wantClosedT && !transport.closed.Load() {
					t.Error("bootstrap cleanup did not release AIBinder transport before waiting")
				}
				if receiver >= 0 {
					if n, err := unix.Read(receiver, make([]byte, 1)); n != 0 || err != nil {
						t.Errorf("bootstrap cleanup did not revoke kill writer: n=%d err=%v", n, err)
					}
				}
			}
			host := New(&bootstrapProxy{spawn: func(int64) (proxy.SpawnedExecutor, error) {
				if tc.spawnErr != nil {
					return nil, tc.spawnErr
				}
				return &retirementEmployee{
					wait: func() error {
						checkCleanup()
						detached = true
						return nil
					},
					abort: func() error {
						checkCleanup()
						aborted = true
						return nil
					},
				}, nil
			}}, nil, nil)
			host.openTransport = func(proxy.SpawnedExecutor) (ExecutorTransport, error) {
				if tc.openErr != nil {
					return nil, tc.openErr
				}
				return transport, nil
			}
			memory, err := host.NewMemoryFile("bootstrap-error-test")
			if err != nil {
				t.Fatal(err)
			}
			defer memory.Destroy()
			attachment, err := host.Attach(context.Background(), &hostedpb.ExecutorBootstrap{MaximumThreads: 3}, memory)
			if attachment != nil || err == nil {
				t.Fatalf("failed bootstrap returned (%v, %v)", attachment, err)
			}
			if aborted != tc.wantAbort || detached != tc.wantDetach {
				t.Fatalf("cleanup path mismatch: aborted=%t (want %t), detached=%t (want %t), err=%v",
					aborted, tc.wantAbort, detached, tc.wantDetach, err)
			}
			for _, want := range []error{tc.spawnErr, tc.openErr, tc.attachErr} {
				if want != nil && !strings.Contains(err.Error(), want.Error()) {
					t.Fatalf("lost original error %q: %v", want, err)
				}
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
			transport := newFakeTransport()
			attachment := &Attachment{kill: kill, transport: transport,
				employee: &retirementEmployee{wait: func() error {
					calls.Add(1)
					if !transport.closed.Load() {
						t.Error("AIBinder transport was not closed before waiting for death")
					}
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
	attachment := &Attachment{transport: newFakeTransport(), kill: kill,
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

func TestCommitCapacityProtocolAlignment(t *testing.T) {
	var h Host
	if err := h.CommitCapacity(0); err == nil {
		t.Fatal("CommitCapacity(0) succeeded, want error")
	}
	if err := h.CommitCapacity(hosted.GuestPageSize); err == nil {
		t.Fatalf("CommitCapacity(%d) succeeded, want ProtocolAlign(%d) alignment error", hosted.GuestPageSize, hosted.ProtocolAlign)
	}
	if err := h.CommitCapacity(hosted.ProtocolAlign); err != nil {
		t.Fatalf("CommitCapacity(%d) failed: %v", hosted.ProtocolAlign, err)
	}
	if got := h.LogicalCapacity(); got != hosted.ProtocolAlign {
		t.Fatalf("LogicalCapacity() = %d, want %d", got, hosted.ProtocolAlign)
	}
	if err := h.CommitCapacity(2 * hosted.ProtocolAlign); err == nil {
		t.Fatal("second CommitCapacity succeeded, want error")
	}
}
