//go:build linux || android

package hostdev

import (
	stdctx "context"
	"errors"
	"fmt"
	"io"
	"os"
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
// The lifetime of the returned connection is bound to ctx.
func DialP2pDbus(ctx stdctx.Context, socketPath string, ensureHost EnsureHostFunc) (*dbus.Conn, error) {
	conn, err := dialP2pDbusOnce(ctx, socketPath)
	if err == nil {
		return conn, nil
	}
	if ensureHost == nil || !isHostGoneErr(err) {
		return nil, err
	}
	if healErr := ensureHost(ctx); healErr != nil {
		return nil, healErr
	}
	return dialP2pDbusOnce(ctx, socketPath)
}

func dialP2pDbusOnce(ctx stdctx.Context, socketPath string) (*dbus.Conn, error) {
	addr := "unix:path=" + socketPath
	conn, err := dbus.Dial(
		addr,
		dbus.WithContext(ctx),
		dbus.WithIncomingInterceptor(normalizeEmptyFDLists),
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

// normalizeEmptyFDLists works around godbus leaving empty `ah` fields as
// []dbus.UnixFDIndex (instead of []dbus.UnixFD) whenever unixfds == 0.
func normalizeEmptyFDLists(msg *dbus.Message) {
	for i, v := range msg.Body {
		if idx, ok := v.([]dbus.UnixFDIndex); ok && len(idx) == 0 {
			msg.Body[i] = []dbus.UnixFD(nil)
		}
	}
}

func isHostGoneErr(err error) bool {
	return errors.Is(err, unix.ENOENT) ||
		errors.Is(err, unix.ECONNREFUSED) ||
		errors.Is(err, unix.ECONNRESET) ||
		errors.Is(err, unix.EPIPE) ||
		errors.Is(err, os.ErrNotExist) ||
		errors.Is(err, io.EOF)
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

// TakeUnixFDs marks every godbus-received SCM_RIGHTS FD close-on-exec.
func TakeUnixFDs(fds []dbus.UnixFD) []int {
	if len(fds) == 0 {
		return nil
	}
	out := make([]int, len(fds))
	for i, fd := range fds {
		out[i] = TakeUnixFD(fd)
	}
	return out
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
