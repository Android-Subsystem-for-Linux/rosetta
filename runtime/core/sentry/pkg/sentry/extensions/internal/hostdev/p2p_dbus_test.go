//go:build linux || android

package hostdev

import (
	stdctx "context"
	"errors"
	"path/filepath"
	"testing"

	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

func TestDbusErrToErrnoAndLinux(t *testing.T) {
	cases := []struct {
		err  error
		want unix.Errno
	}{
		{dbus.Error{Name: "dev.asl.Error.ERFKILL", Body: []any{"rfkill"}}, unix.ERFKILL},
		{dbus.Error{Name: "dev.asl.Error.EAGAIN"}, unix.EAGAIN},
		{dbus.Error{Name: "dev.asl.Error.EOPNOTSUPP"}, unix.EOPNOTSUPP},
		{dbus.Error{Name: "dev.asl.Error.E250"}, unix.Errno(250)},
		{unix.EBUSY, unix.EBUSY},
	}
	for _, tc := range cases {
		got, ok := DbusErrToErrno(tc.err)
		if !ok || got != tc.want {
			t.Fatalf("DbusErrToErrno(%v) = (%v, %v), want (%v, true)", tc.err, got, ok, tc.want)
		}
	}
	if _, ok := DbusErrToErrno(dbus.Error{Name: "org.freedesktop.DBus.Error.Failed"}); ok {
		t.Fatal("expected non-ASL D-Bus error to return ok=false")
	}
	if err := DbusErrToLinux(stdctx.DeadlineExceeded, linuxerr.EIO); !errors.Is(err, linuxerr.ETIMEDOUT) {
		t.Fatalf("DeadlineExceeded -> %v, want ETIMEDOUT", err)
	}
	if err := DbusErrToLinux(errors.New("boom"), linuxerr.EIO); !errors.Is(err, linuxerr.EIO) {
		t.Fatalf("unknown error -> %v, want EIO fallback", err)
	}
}

func TestOptUnixFDHelpers(t *testing.T) {
	if got := OptUnixFD(-1); len(got) != 0 {
		t.Fatalf("OptUnixFD(-1) = %v, want empty", got)
	}
	if got := OptUnixFD(7); len(got) != 1 || got[0] != 7 {
		t.Fatalf("OptUnixFD(7) = %v, want [7]", got)
	}
	if fd, err := TakeOptUnixFD(nil); err != nil || fd != -1 {
		t.Fatalf("TakeOptUnixFD(nil) = (%d, %v), want (-1, nil)", fd, err)
	}
	pair, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM, 0)
	if err != nil {
		t.Fatalf("socketpair: %v", err)
	}
	fd, err := TakeOptUnixFD([]dbus.UnixFD{dbus.UnixFD(pair[0])})
	if err != nil || fd != pair[0] {
		t.Fatalf("TakeOptUnixFD(1) = (%d, %v)", fd, err)
	}
	flags, err := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0)
	if err != nil || flags&unix.FD_CLOEXEC == 0 {
		t.Fatalf("expected FD_CLOEXEC set on received fd, flags=0x%x err=%v", flags, err)
	}
	_ = unix.Close(pair[0])
	_ = unix.Close(pair[1])

	// >1 FDs returns EINVAL and closes all descriptors.
	pair2, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM, 0)
	if err != nil {
		t.Fatalf("socketpair2: %v", err)
	}
	if _, err := TakeOptUnixFD([]dbus.UnixFD{dbus.UnixFD(pair2[0]), dbus.UnixFD(pair2[1])}); !errors.Is(err, unix.EINVAL) {
		t.Fatalf("TakeOptUnixFD(2) err = %v, want EINVAL", err)
	}
}

func TestDialP2pDbusInvokesEnsureHostOnENOENT(t *testing.T) {
	sock := filepath.Join(t.TempDir(), "missing.sock")
	called := 0
	_, err := DialP2pDbus(stdctx.Background(), sock, func(stdctx.Context) error {
		called++
		return errors.New("heal failed")
	})
	if err == nil || called != 1 {
		t.Fatalf("DialP2pDbus(ENOENT) = (err=%v, called=%d), want err & called=1", err, called)
	}
}

func TestTakeUnixFDAndSlice(t *testing.T) {
	if got := TakeUnixFDs(nil); got != nil {
		t.Fatalf("TakeUnixFDs(nil) = %v, want nil", got)
	}
	pair, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM, 0)
	if err != nil {
		t.Fatalf("socketpair: %v", err)
	}
	defer func() {
		_ = unix.Close(pair[0])
		_ = unix.Close(pair[1])
	}()

	got := TakeUnixFDs([]dbus.UnixFD{dbus.UnixFD(pair[0]), dbus.UnixFD(pair[1])})
	if len(got) != 2 || got[0] != pair[0] || got[1] != pair[1] {
		t.Fatalf("TakeUnixFDs = %v, want %v", got, pair)
	}
	for _, fd := range got {
		flags, fErr := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0)
		if fErr != nil || flags&unix.FD_CLOEXEC == 0 {
			t.Fatalf("expected FD_CLOEXEC set on fd %d, flags=0x%x err=%v", fd, flags, fErr)
		}
	}
}
