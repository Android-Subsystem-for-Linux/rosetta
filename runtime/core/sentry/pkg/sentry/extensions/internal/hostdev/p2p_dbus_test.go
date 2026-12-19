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

func TestDbusCodegenGoSmokeTypesAndSignals(t *testing.T) {
	// Compile-time + runtime check that dbus-codegen-go handles h, ah, a(uui), and FD signals.
	var _ func(stdctx.Context, uint32, []struct {
		V0 uint32
		V1 uint32
		V2 int32
	}, []dbus.UnixFD) (uint64, []dbus.UnixFD, error) = (*Smoke1)(nil).Commit
	var _ func(stdctx.Context) (dbus.UnixFD, error) = (*Smoke1)(nil).OpenChannel

	raw := &dbus.Signal{
		Path: "/dev/asl/Smoke",
		Name: InterfaceSmoke1 + ".FlipComplete",
		Body: []any{
			uint64(99),
			[]dbus.UnixFD{dbus.UnixFD(7)},
			[]uint32{1, 2},
			[]dbus.UnixFD{dbus.UnixFD(8), dbus.UnixFD(9)},
		},
	}
	ev, err := LookupSignal(raw)
	if err != nil {
		t.Fatalf("LookupSignal: %v", err)
	}
	flip, ok := ev.(*Smoke1FlipCompleteSignal)
	if !ok {
		t.Fatalf("expected *Smoke1FlipCompleteSignal, got %T", ev)
	}
	if flip.Body.Seq != 99 || len(flip.Body.PresentFence) != 1 || flip.Body.PresentFence[0] != 7 ||
		len(flip.Body.ReleaseHandles) != 2 || len(flip.Body.ReleaseFences) != 2 {
		t.Fatalf("unexpected FlipComplete body: %+v", flip.Body)
	}
}
