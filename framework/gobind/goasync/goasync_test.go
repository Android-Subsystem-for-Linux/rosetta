package goasync

import (
	"bytes"
	"context"
	"errors"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

type testVoidCompletion struct {
	resolved chan struct{}
	rejected chan rejectEvent
}

type rejectEvent struct {
	msg      string
	canceled bool
}

func newTestVoidCompletion() *testVoidCompletion {
	return &testVoidCompletion{
		resolved: make(chan struct{}, 1),
		rejected: make(chan rejectEvent, 1),
	}
}

func (c *testVoidCompletion) Resolve() {
	c.resolved <- struct{}{}
}

func (c *testVoidCompletion) Reject(msg string, canceled bool) {
	c.rejected <- rejectEvent{msg: msg, canceled: canceled}
}

type testInt64Completion struct {
	resolved chan int64
	rejected chan rejectEvent
}

func (c *testInt64Completion) Resolve(v int64) { c.resolved <- v }
func (c *testInt64Completion) Reject(msg string, canceled bool) {
	c.rejected <- rejectEvent{msg: msg, canceled: canceled}
}

func TestRunResolvesAndRejects(t *testing.T) {
	cb := &testInt64Completion{
		resolved: make(chan int64, 1),
		rejected: make(chan rejectEvent, 1),
	}
	RunInt64(cb, func(context.Context) (int64, error) {
		return 42, nil
	})
	if got := <-cb.resolved; got != 42 {
		t.Fatalf("got %d, want 42", got)
	}

	errCB := newTestVoidCompletion()
	RunVoid(errCB, func(context.Context) error {
		return errors.New("boom")
	})
	ev := <-errCB.rejected
	if ev.canceled || ev.msg != "boom" {
		t.Fatalf("got reject %+v, want {boom false}", ev)
	}
}

func TestRunRecoversPanic(t *testing.T) {
	cb := newTestVoidCompletion()
	RunVoid(cb, func(context.Context) error {
		panic("unexpected crash")
	})
	ev := <-cb.rejected
	if ev.canceled || !strings.Contains(ev.msg, "unexpected crash") {
		t.Fatalf("got reject %+v, want non-canceled panic message", ev)
	}
}

func TestRunCancelPropagatesToContext(t *testing.T) {
	started := make(chan struct{})
	cb := newTestVoidCompletion()
	handle := RunVoid(cb, func(ctx context.Context) error {
		close(started)
		<-ctx.Done()
		return ctx.Err()
	})
	<-started
	handle.Cancel()
	handle.Cancel() // idempotent

	ev := <-cb.rejected
	if !ev.canceled {
		t.Fatalf("expected canceled=true, got %+v", ev)
	}
}

func TestRunTimeoutErrorIsNotCallerCancellation(t *testing.T) {
	cb := newTestVoidCompletion()
	RunVoid(cb, func(ctx context.Context) error {
		tctx, cancel := context.WithTimeout(ctx, time.Millisecond)
		defer cancel()
		<-tctx.Done()
		return tctx.Err()
	})
	ev := <-cb.rejected
	if ev.canceled {
		t.Fatalf("deadline exceeded inside work should not report canceled=true: %+v", ev)
	}
}

func TestAwaitResolvesAndRejects(t *testing.T) {
	got, err := AwaitBytes(context.Background(), func(cb BytesCompletion) CancelHandle {
		go cb.Resolve([]byte("hello"))
		return &cancelFunc{}
	})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if !bytes.Equal(got, []byte("hello")) {
		t.Fatalf("got %q, want hello", got)
	}

	_, err = AwaitString(context.Background(), func(cb StringCompletion) CancelHandle {
		go cb.Reject("host failed", false)
		return &cancelFunc{}
	})
	if err == nil || err.Error() != "host failed" {
		t.Fatalf("got err %v, want host failed", err)
	}
}

func TestAwaitWaitsForHostCleanupOnCancel(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	var cleanupDone atomic.Bool
	started := make(chan struct{})
	cancelRequested := make(chan struct{})
	allowCleanup := make(chan struct{})

	done := make(chan error, 1)
	go func() {
		done <- AwaitVoid(ctx, func(cb VoidCompletion) CancelHandle {
			close(started)
			return &cancelFunc{fn: func() {
				close(cancelRequested)
				go func() {
					<-allowCleanup
					cleanupDone.Store(true)
					cb.Reject("cancelled", true)
				}()
			}}
		})
	}()

	<-started
	cancel()
	<-cancelRequested

	select {
	case err := <-done:
		t.Fatalf("AwaitVoid returned early (%v) before host cleanup finished", err)
	case <-time.After(20 * time.Millisecond):
	}

	close(allowCleanup)
	err := <-done
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("got err %v, want context.Canceled", err)
	}
	if !cleanupDone.Load() {
		t.Fatal("expected cleanupDone=true before AwaitVoid returned")
	}
}

func TestAwaitPreCanceledContextDoesNotInvokeStart(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	cancel()

	called := false
	err := AwaitVoid(ctx, func(cb VoidCompletion) CancelHandle {
		called = true
		return &cancelFunc{}
	})
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("got err %v, want context.Canceled", err)
	}
	if called {
		t.Fatal("start should not have been called for already-canceled context")
	}
}

func TestAwaitPreservesResolvedValueOnCancelRace(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	cancelSignaled := make(chan struct{})

	got, err := AwaitInt64(ctx, func(cb Int64Completion) CancelHandle {
		go func() {
			<-cancelSignaled
			cb.Resolve(99)
		}()
		cancel()
		return &cancelFunc{fn: func() {
			close(cancelSignaled)
		}}
	})
	if err != nil {
		t.Fatalf("expected resolved value on cancel race, got err %v", err)
	}
	if got != 99 {
		t.Fatalf("got %d, want 99", got)
	}
}

func TestAwaitBytesClonesTransientInput(t *testing.T) {
	transient := []byte("transient-jni-buffer")
	got, err := AwaitBytes(context.Background(), func(cb BytesCompletion) CancelHandle {
		// Simulate gomobile modeTransient: mutate the buffer right after Resolve returns.
		cb.Resolve(transient)
		for i := range transient {
			transient[i] = 'X'
		}
		return &cancelFunc{}
	})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if !bytes.Equal(got, []byte("transient-jni-buffer")) {
		t.Fatalf("AwaitBytes aliased transient input: got %q", got)
	}
}

func TestHandlesAndCompletionsAreHashableForGobindSeq(t *testing.T) {
	// gomobile seq.ToRefNum indexes every Go object crossing JNI in map[any]int32.
	refs := make(map[any]int32)
	cb := newTestVoidCompletion()
	handle := RunVoid(cb, func(context.Context) error { return nil })
	refs[handle] = 1
	<-cb.resolved

	_ = AwaitVoid(context.Background(), func(c VoidCompletion) CancelHandle {
		refs[c] = 2
		c.Resolve()
		return &cancelFunc{}
	})
	_, _ = AwaitInt64(context.Background(), func(c Int64Completion) CancelHandle {
		refs[c] = 3
		c.Resolve(1)
		return &cancelFunc{}
	})
	_, _ = AwaitString(context.Background(), func(c StringCompletion) CancelHandle {
		refs[c] = 4
		c.Resolve("ok")
		return &cancelFunc{}
	})
	_, _ = AwaitBytes(context.Background(), func(c BytesCompletion) CancelHandle {
		refs[c] = 5
		c.Resolve([]byte("ok"))
		return &cancelFunc{}
	})
	if len(refs) != 5 {
		t.Fatalf("expected 5 distinct hashable refs, got %d", len(refs))
	}
}
