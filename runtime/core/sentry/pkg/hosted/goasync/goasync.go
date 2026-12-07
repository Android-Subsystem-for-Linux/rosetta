// Package goasync defines the shared gobind async callback/cancellation
// contract and Go helpers bridging goroutines and context.Context with Kotlin
// coroutines.
//
// Only non-generic interfaces are exported as types so golang.org/x/mobile/bind
// generates clean Java interfaces while skipping the generic helper functions.
package goasync

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"sync"
)

// CancelHandle cancels an in-flight asynchronous operation across the gobind
// boundary. Implementations must be safe for concurrent and repeated calls.
type CancelHandle interface {
	Cancel()
}

// VoidCompletion receives the terminal outcome of an async call with no value.
type VoidCompletion interface {
	Resolve()
	Reject(msg string, canceled bool)
}

// Int64Completion receives the terminal outcome of an async call returning int64.
type Int64Completion interface {
	Resolve(value int64)
	Reject(msg string, canceled bool)
}

// StringCompletion receives the terminal outcome of an async call returning string.
type StringCompletion interface {
	Resolve(value string)
	Reject(msg string, canceled bool)
}

// BytesCompletion receives the terminal outcome of an async call returning []byte.
type BytesCompletion interface {
	Resolve(value []byte)
	Reject(msg string, canceled bool)
}

// cancelFunc uses a pointer receiver because gomobile's seq.ToRefNum stores
// returned Go interface values as keys in a map[interface{}]int32; a struct
// value containing a func field would panic as an unhashable map key.
type cancelFunc struct {
	fn context.CancelFunc
}

func (c *cancelFunc) Cancel() {
	if c != nil && c.fn != nil {
		c.fn()
	}
}

// Run executes fn in a goroutine with a cancellable context, delivering its
// terminal outcome to resolve or reject, and returns a CancelHandle that
// cancels the context. Panics in fn are recovered and delivered to reject.
//
// Callers invoked from Java/Kotlin through gomobile MUST synchronously copy
// (bytes.Clone) or unmarshal any []byte parameters before calling Run: gomobile
// passes Java byte[] arguments in modeTransient (GetByteArrayElements without
// copy) and releases the backing array as soon as the Go entry point returns.
func Run[T any](
	resolve func(T),
	reject func(msg string, canceled bool),
	fn func(context.Context) (T, error),
) CancelHandle {
	ctx, cancel := context.WithCancel(context.Background())
	go func() {
		defer cancel()
		defer func() {
			if r := recover(); r != nil {
				reject(fmt.Sprintf("panic: %v", r), false)
			}
		}()
		value, err := fn(ctx)
		if err != nil {
			canceled := errors.Is(err, context.Canceled) || errors.Is(ctx.Err(), context.Canceled)
			reject(err.Error(), canceled)
			return
		}
		resolve(value)
	}()
	return &cancelFunc{fn: cancel}
}

// RunVoid executes an error-only Go function asynchronously for VoidCompletion.
func RunVoid(cb VoidCompletion, fn func(context.Context) error) CancelHandle {
	return Run(
		func(struct{}) { cb.Resolve() },
		cb.Reject,
		func(ctx context.Context) (struct{}, error) {
			return struct{}{}, fn(ctx)
		},
	)
}

// RunInt64 executes a Go function returning int64 asynchronously for Int64Completion.
func RunInt64(cb Int64Completion, fn func(context.Context) (int64, error)) CancelHandle {
	return Run(cb.Resolve, cb.Reject, fn)
}

// RunString executes a Go function returning string asynchronously for StringCompletion.
func RunString(cb StringCompletion, fn func(context.Context) (string, error)) CancelHandle {
	return Run(cb.Resolve, cb.Reject, fn)
}

// RunBytes executes a Go function returning []byte asynchronously for BytesCompletion.
func RunBytes(cb BytesCompletion, fn func(context.Context) ([]byte, error)) CancelHandle {
	return Run(cb.Resolve, cb.Reject, fn)
}

type asyncResult[T any] struct {
	value    T
	err      error
	canceled bool
}

// Await bridges a callback-based host call (Go -> Kotlin) into a synchronous,
// context-cancellable Go call.
//
// When ctx is canceled, Await invokes handle.Cancel() and waits for the host
// callback to report completion before returning so host-side finally blocks
// (such as closing borrowed FDs) finish before Go reclaims caller resources.
func Await[T any](
	ctx context.Context,
	start func(resolve func(T), reject func(msg string, canceled bool)) CancelHandle,
) (T, error) {
	var zero T
	if err := ctx.Err(); err != nil {
		return zero, err
	}

	ch := make(chan asyncResult[T], 1)
	var once sync.Once
	resolve := func(value T) {
		once.Do(func() {
			ch <- asyncResult[T]{value: value}
		})
	}
	reject := func(msg string, canceled bool) {
		once.Do(func() {
			var err error
			if canceled {
				err = context.Canceled
			} else {
				err = errors.New(msg)
			}
			ch <- asyncResult[T]{err: err, canceled: canceled}
		})
	}

	handle := start(resolve, reject)

	select {
	case res := <-ch:
		return res.value, res.err
	case <-ctx.Done():
		if handle != nil {
			handle.Cancel()
		}
		res := <-ch
		if res.err == nil {
			return res.value, nil
		}
		if res.canceled {
			return zero, ctx.Err()
		}
		return zero, res.err
	}
}

// Completion wrappers use pointer receivers so gomobile's seq.ToRefNum can
// hash them as map[interface{}]int32 keys when passing callbacks to Java.
type voidCompletion struct {
	resolve func(struct{})
	reject  func(string, bool)
}

func (c *voidCompletion) Resolve()                         { c.resolve(struct{}{}) }
func (c *voidCompletion) Reject(msg string, canceled bool) { c.reject(msg, canceled) }

type int64Completion struct {
	resolve func(int64)
	reject  func(string, bool)
}

func (c *int64Completion) Resolve(value int64)              { c.resolve(value) }
func (c *int64Completion) Reject(msg string, canceled bool) { c.reject(msg, canceled) }

type stringCompletion struct {
	resolve func(string)
	reject  func(string, bool)
}

func (c *stringCompletion) Resolve(value string)             { c.resolve(value) }
func (c *stringCompletion) Reject(msg string, canceled bool) { c.reject(msg, canceled) }

type bytesCompletion struct {
	resolve func([]byte)
	reject  func(string, bool)
}

func (c *bytesCompletion) Resolve(value []byte) {
	// gomobile passes Java byte[] arguments in modeTransient (GetByteArrayElements
	// without copy) and releases the array as soon as Resolve returns. Clone into
	// Go-owned memory before delivering to the awaiting goroutine.
	c.resolve(bytes.Clone(value))
}
func (c *bytesCompletion) Reject(msg string, canceled bool) { c.reject(msg, canceled) }

// AwaitVoid awaits a host async call accepting VoidCompletion.
func AwaitVoid(ctx context.Context, start func(VoidCompletion) CancelHandle) error {
	_, err := Await(ctx, func(resolve func(struct{}), reject func(string, bool)) CancelHandle {
		return start(&voidCompletion{resolve: resolve, reject: reject})
	})
	return err
}

// AwaitInt64 awaits a host async call accepting Int64Completion.
func AwaitInt64(ctx context.Context, start func(Int64Completion) CancelHandle) (int64, error) {
	return Await(ctx, func(resolve func(int64), reject func(string, bool)) CancelHandle {
		return start(&int64Completion{resolve: resolve, reject: reject})
	})
}

// AwaitString awaits a host async call accepting StringCompletion.
func AwaitString(ctx context.Context, start func(StringCompletion) CancelHandle) (string, error) {
	return Await(ctx, func(resolve func(string), reject func(string, bool)) CancelHandle {
		return start(&stringCompletion{resolve: resolve, reject: reject})
	})
}

// AwaitBytes awaits a host async call accepting BytesCompletion.
func AwaitBytes(ctx context.Context, start func(BytesCompletion) CancelHandle) ([]byte, error) {
	return Await(ctx, func(resolve func([]byte), reject func(string, bool)) CancelHandle {
		return start(&bytesCompletion{resolve: resolve, reject: reject})
	})
}
