//go:build linux || android

package hostdev

import (
	stdctx "context"
	"errors"
	"fmt"
	"io"
	"os"
	"reflect"
	"strconv"
	"strings"
	"sync"

	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/syserr"
)

// DbusErrorPrefix is the wire error name prefix emitted by ASL P2P D-Bus services.
const DbusErrorPrefix = "dev.asl.Error."

// EnsureHostFunc wakes or restarts an on-demand host singleton Trade when its
// Unix socket is missing (ENOENT) or stale (ECONNREFUSED).
type EnsureHostFunc func(stdctx.Context) error

var (
	dbusErrnoOnce sync.Once
	dbusErrnoMap  map[string]unix.Errno
)

func lookupErrnoByName(name string) (unix.Errno, bool) {
	dbusErrnoOnce.Do(func() {
		dbusErrnoMap = make(map[string]unix.Errno, 140)
		for n := unix.Errno(1); n <= 255; n++ {
			if sym := unix.ErrnoName(n); sym != "" {
				dbusErrnoMap[sym] = n
			}
		}
		// Standard Linux aliases sharing a numeric errno with another POSIX name.
		dbusErrnoMap["EOPNOTSUPP"] = unix.EOPNOTSUPP
		dbusErrnoMap["EWOULDBLOCK"] = unix.EWOULDBLOCK
		dbusErrnoMap["EDEADLOCK"] = unix.EDEADLOCK
	})
	errno, ok := dbusErrnoMap[name]
	return errno, ok
}

// DialP2pDbus opens a peer-to-peer AF_UNIX D-Bus connection authenticated with
// SASL EXTERNAL and Unix FD passing enabled. When the socket is missing or stale
// and ensureHost is provided, it invokes ensureHost once and retries.
//
// Both dial/heal cancellation and the returned connection lifetime are bound to ctx.
func DialP2pDbus(ctx stdctx.Context, socketPath string, ensureHost EnsureHostFunc) (*dbus.Conn, error) {
	return DialP2pDbusWithConnCtx(ctx, ctx, socketPath, ensureHost)
}

// DialP2pDbusWithConnCtx separates dialCtx (governing ensureHost/dial cancellation)
// from connCtx (governing the long-lived D-Bus connection lifetime).
func DialP2pDbusWithConnCtx(dialCtx, connCtx stdctx.Context, socketPath string, ensureHost EnsureHostFunc) (*dbus.Conn, error) {
	if err := dialCtx.Err(); err != nil {
		return nil, err
	}
	conn, err := dialP2pDbusOnce(connCtx, socketPath)
	if err == nil {
		return conn, nil
	}
	if ensureHost == nil || !isHostGoneErr(err) {
		return nil, err
	}
	if healErr := ensureHost(dialCtx); healErr != nil {
		return nil, healErr
	}
	if err := dialCtx.Err(); err != nil {
		return nil, err
	}
	return dialP2pDbusOnce(connCtx, socketPath)
}

func dialP2pDbusOnce(ctx stdctx.Context, socketPath string) (*dbus.Conn, error) {
	addr := "unix:path=" + socketPath
	conn, err := dbus.Dial(
		addr,
		dbus.WithContext(ctx),
		dbus.WithSignalHandler(newOrderedFDSignalHandler()),
	)
	if err != nil {
		return nil, err
	}
	if err := conn.Auth([]dbus.Auth{dbus.AuthExternal(strconv.Itoa(os.Getuid()))}); err != nil {
		_ = conn.Close()
		return nil, fmt.Errorf("p2p dbus auth %s: %w", socketPath, err)
	}
	if !conn.SupportsUnixFDs() {
		_ = conn.Close()
		return nil, fmt.Errorf("p2p dbus %s: peer does not support Unix FD passing", socketPath)
	}
	return conn, nil
}

func isHostGoneErr(err error) bool {
	return errors.Is(err, unix.ENOENT) ||
		errors.Is(err, unix.ECONNREFUSED) ||
		errors.Is(err, unix.ECONNRESET) ||
		errors.Is(err, unix.EPIPE) ||
		errors.Is(err, os.ErrNotExist) ||
		errors.Is(err, io.EOF)
}

// IsDbusMethodError reports whether err is a structured dev.asl.Error.* D-Bus
// method error reply from a live peer (as opposed to a transport/socket error).
func IsDbusMethodError(err error) bool {
	var derr dbus.Error
	return errors.As(err, &derr) && strings.HasPrefix(derr.Name, DbusErrorPrefix)
}

// DbusErrToErrno extracts a Linux errno from a dev.asl.Error.<NAME> D-Bus reply
// or an underlying unix.Errno.
func DbusErrToErrno(err error) (unix.Errno, bool) {
	var derr dbus.Error
	if errors.As(err, &derr) && strings.HasPrefix(derr.Name, DbusErrorPrefix) {
		suffix := strings.TrimPrefix(derr.Name, DbusErrorPrefix)
		if errno, ok := lookupErrnoByName(suffix); ok {
			return errno, true
		}
		if strings.HasPrefix(suffix, "E") {
			if n, convErr := strconv.Atoi(suffix[1:]); convErr == nil && n > 0 {
				return unix.Errno(n), true
			}
		}
	}
	var errno unix.Errno
	if errors.As(err, &errno) {
		return errno, true
	}
	return 0, false
}

// DbusErrToLinux maps a D-Bus call error to a gVisor linuxerr error.
func DbusErrToLinux(err error, fallback error) error {
	if errno, ok := DbusErrToErrno(err); ok {
		return linuxerr.ErrorFromUnix(errno)
	}
	if errors.Is(err, stdctx.DeadlineExceeded) {
		return linuxerr.ETIMEDOUT
	}
	if errors.Is(err, stdctx.Canceled) {
		return linuxerr.EINTR
	}
	return fallback
}

// DbusErrToSyserr maps a D-Bus call error to a gVisor *syserr.Error.
func DbusErrToSyserr(err error, fallback *syserr.Error) *syserr.Error {
	if errno, ok := DbusErrToErrno(err); ok {
		return syserr.FromError(linuxerr.ErrorFromUnix(errno))
	}
	if errors.Is(err, stdctx.DeadlineExceeded) {
		return syserr.ErrTimedOut
	}
	if errors.Is(err, stdctx.Canceled) {
		return syserr.ErrInterrupted
	}
	return fallback
}

// TakeUnixFD marks a godbus-received SCM_RIGHTS FD close-on-exec and returns its raw FD.
func TakeUnixFD(fd dbus.UnixFD) int {
	raw := int(fd)
	if raw >= 0 {
		unix.CloseOnExec(raw)
	}
	return raw
}

// CloseSignalFDs recursively closes any Unix FDs carried in sig.Body.
func CloseSignalFDs(sig *dbus.Signal) {
	if sig == nil {
		return
	}
	closeDbusValueFDs(sig.Body)
}

func closeDbusValueFDs(v any) {
	if v == nil {
		return
	}
	switch x := v.(type) {
	case dbus.UnixFD:
		if int(x) >= 0 {
			_ = unix.Close(int(x))
		}
	case []dbus.UnixFD:
		for _, fd := range x {
			if int(fd) >= 0 {
				_ = unix.Close(int(fd))
			}
		}
	case dbus.Variant:
		closeDbusValueFDs(x.Value())
	case []any:
		for _, item := range x {
			closeDbusValueFDs(item)
		}
	default:
		rv := reflect.ValueOf(v)
		switch rv.Kind() {
		case reflect.Slice, reflect.Array:
			for i := range rv.Len() {
				closeDbusValueFDs(rv.Index(i).Interface())
			}
		case reflect.Map:
			iter := rv.MapRange()
			for iter.Next() {
				closeDbusValueFDs(iter.Value().Interface())
			}
		}
	}
}

// orderedFDSignalHandler delivers signals strictly in wire order without spawning
// racing goroutines, and closes any SCM_RIGHTS FDs in signals dropped on shutdown,
// listener removal, or when no listener is registered.
type orderedFDSignalHandler struct {
	mu      sync.RWMutex
	closed  bool
	signals []*orderedFDSignalChannel
}

func newOrderedFDSignalHandler() dbus.SignalHandler {
	return &orderedFDSignalHandler{}
}

func (sh *orderedFDSignalHandler) DeliverSignal(_, _ string, signal *dbus.Signal) {
	sh.mu.RLock()
	defer sh.mu.RUnlock()
	if sh.closed || len(sh.signals) == 0 {
		CloseSignalFDs(signal)
		return
	}
	for _, sc := range sh.signals {
		sc.in <- signal
	}
}

func (sh *orderedFDSignalHandler) Terminate() {
	sh.mu.Lock()
	defer sh.mu.Unlock()
	if sh.closed {
		return
	}
	for _, sc := range sh.signals {
		sc.stop()
		close(sc.ch)
	}
	sh.closed = true
	sh.signals = nil
}

func (sh *orderedFDSignalHandler) AddSignal(ch chan<- *dbus.Signal) {
	sh.mu.Lock()
	defer sh.mu.Unlock()
	if sh.closed {
		return
	}
	sh.signals = append(sh.signals, newOrderedFDSignalChannel(ch))
}

func (sh *orderedFDSignalHandler) RemoveSignal(ch chan<- *dbus.Signal) {
	sh.mu.Lock()
	defer sh.mu.Unlock()
	if sh.closed {
		return
	}
	for i := len(sh.signals) - 1; i >= 0; i-- {
		if ch == sh.signals[i].ch {
			sh.signals[i].stop()
			copy(sh.signals[i:], sh.signals[i+1:])
			sh.signals[len(sh.signals)-1] = nil
			sh.signals = sh.signals[:len(sh.signals)-1]
		}
	}
}

type orderedFDSignalChannel struct {
	ch   chan<- *dbus.Signal
	in   chan *dbus.Signal
	done chan struct{}
}

func newOrderedFDSignalChannel(ch chan<- *dbus.Signal) *orderedFDSignalChannel {
	sc := &orderedFDSignalChannel{
		ch:   ch,
		in:   make(chan *dbus.Signal),
		done: make(chan struct{}),
	}
	go sc.pump()
	return sc
}

func (sc *orderedFDSignalChannel) pump() {
	defer close(sc.done)
	var queue []*dbus.Signal
	defer func() {
		for _, sig := range queue {
			CloseSignalFDs(sig)
		}
	}()
	for {
		if len(queue) == 0 {
			sig, ok := <-sc.in
			if !ok {
				return
			}
			queue = append(queue, sig)
		}
		select {
		case sc.ch <- queue[0]:
			copy(queue, queue[1:])
			queue[len(queue)-1] = nil
			queue = queue[:len(queue)-1]
		case sig, ok := <-sc.in:
			if !ok {
				return
			}
			queue = append(queue, sig)
		}
	}
}

func (sc *orderedFDSignalChannel) stop() {
	close(sc.in)
	<-sc.done
}

// TakeOptUnixFD decodes the workspace 0..1 optional FD convention, marking any
// received FD close-on-exec. Returns -1 when absent.
func TakeOptUnixFD(fds []dbus.UnixFD) (int, error) {
	switch len(fds) {
	case 0:
		return -1, nil
	case 1:
		return TakeUnixFD(fds[0]), nil
	default:
		for _, fd := range fds {
			if int(fd) >= 0 {
				_ = unix.Close(int(fd))
			}
		}
		return -1, unix.EINVAL
	}
}

// OptUnixFD encodes a single optional FD (< 0 means absent) as a 0..1 slice.
func OptUnixFD(fd int) []dbus.UnixFD {
	if fd < 0 {
		return nil
	}
	return []dbus.UnixFD{dbus.UnixFD(fd)}
}
