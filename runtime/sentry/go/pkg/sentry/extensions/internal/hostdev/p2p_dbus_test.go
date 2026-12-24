//go:build linux || android

package hostdev

import (
	"bytes"
	stdctx "context"
	"encoding/binary"
	"errors"
	"os"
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
	dir, err := os.MkdirTemp("", "d")
	if err != nil {
		t.Fatalf("MkdirTemp: %v", err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	sock := filepath.Join(dir, "m.sock")
	called := 0
	_, err = DialP2pDbus(stdctx.Background(), sock, func(stdctx.Context) error {
		called++
		return errors.New("heal failed")
	})
	if err == nil || called != 1 {
		t.Fatalf("DialP2pDbus(ENOENT) = (err=%v, called=%d), want err & called=1", err, called)
	}
}

func TestIsDbusMethodError(t *testing.T) {
	if !IsDbusMethodError(dbus.Error{Name: "dev.asl.Error.EINVAL"}) {
		t.Fatal("expected dev.asl.Error.EINVAL to be classified as D-Bus method error")
	}
	if IsDbusMethodError(unix.EPIPE) {
		t.Fatal("raw unix.EPIPE must not be classified as D-Bus method error")
	}
	if IsDbusMethodError(dbus.Error{Name: "org.freedesktop.DBus.Error.Failed"}) {
		t.Fatal("non-ASL error name must not match IsDbusMethodError")
	}
}

func TestOrderedFDSignalHandlerPreservesOrderAndClosesDroppedFDs(t *testing.T) {
	h := newOrderedFDSignalHandler().(*orderedFDSignalHandler)
	// Signal delivered with zero listeners must immediately close carried FDs.
	efd0, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("eventfd0: %v", err)
	}
	h.DeliverSignal("dev.asl.Test", "Ev", &dbus.Signal{Body: []any{[]dbus.UnixFD{dbus.UnixFD(efd0)}}})
	if err := unix.Close(efd0); !errors.Is(err, unix.EBADF) {
		t.Fatalf("expected efd0 closed when dropped with no listeners, Close err=%v", err)
	}

	ch := make(chan *dbus.Signal, 1)
	h.AddSignal(ch)
	for i := uint32(0); i < 8; i++ {
		h.DeliverSignal("dev.asl.Test", "Seq", &dbus.Signal{Body: []any{i}})
	}
	for i := uint32(0); i < 8; i++ {
		got := <-ch
		if got.Body[0].(uint32) != i {
			t.Fatalf("out-of-order signal: got %v, want %d", got.Body[0], i)
		}
	}

	// Fill channel buffer and queue a second FD-bearing signal, then Terminate without draining.
	efd1, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("eventfd1: %v", err)
	}
	efd2, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		_ = unix.Close(efd1)
		t.Fatalf("eventfd2: %v", err)
	}
	h.DeliverSignal("dev.asl.Test", "Fill", &dbus.Signal{Body: []any{dbus.UnixFD(efd1)}})
	h.DeliverSignal("dev.asl.Test", "Queued", &dbus.Signal{Body: []any{[]dbus.UnixFD{dbus.UnixFD(efd2)}}})
	h.Terminate()

	// Queued signal's FD must be closed on Terminate; delivered signal's FD is owned by ch consumer.
	if err := unix.Close(efd2); !errors.Is(err, unix.EBADF) {
		t.Fatalf("expected queued efd2 closed on Terminate, Close err=%v", err)
	}
	if delivered, ok := <-ch; ok {
		CloseSignalFDs(delivered)
	}
	if err := unix.Close(efd1); !errors.Is(err, unix.EBADF) {
		t.Fatalf("expected efd1 closed via CloseSignalFDs, Close err=%v", err)
	}
}

func TestGodbusNestedFDContainersAndZeroFDRejection(t *testing.T) {
	// Nested aah and a{sh} with FDs must decode as [][]dbus.UnixFD and map[string]dbus.UnixFD.
	msg := &dbus.Message{
		Type: dbus.TypeSignal,
		Headers: map[dbus.HeaderField]dbus.Variant{
			dbus.FieldPath:      dbus.MakeVariant(dbus.ObjectPath("/dev/asl/Test")),
			dbus.FieldInterface: dbus.MakeVariant("dev.asl.Test1"),
			dbus.FieldMember:    dbus.MakeVariant("Nested"),
			dbus.FieldSignature: dbus.MakeVariant(dbus.ParseSignatureMust("aaha{sh}ah")),
		},
		Body: []any{
			[][]dbus.UnixFD{{dbus.UnixFD(10)}, {}},
			map[string]dbus.UnixFD{"k": dbus.UnixFD(11)},
			[]dbus.UnixFD{},
		},
	}
	var wire bytes.Buffer
	fds, err := msg.EncodeToWithFDs(&wire, binary.LittleEndian)
	if err != nil {
		t.Fatalf("EncodeToWithFDs: %v", err)
	}
	decoded, err := dbus.DecodeMessageWithFDs(bytes.NewReader(wire.Bytes()), fds)
	if err != nil {
		t.Fatalf("DecodeMessageWithFDs(nested): %v", err)
	}
	aah, ok := decoded.Body[0].([][]dbus.UnixFD)
	if !ok || len(aah) != 2 || len(aah[0]) != 1 || aah[0][0] != 10 || len(aah[1]) != 0 {
		t.Fatalf("unexpected aah: %#v", decoded.Body[0])
	}
	m, ok := decoded.Body[1].(map[string]dbus.UnixFD)
	if !ok || m["k"] != 11 {
		t.Fatalf("unexpected a{sh}: %#v", decoded.Body[1])
	}
	emptyAh, ok := decoded.Body[2].([]dbus.UnixFD)
	if !ok || len(emptyAh) != 0 {
		t.Fatalf("unexpected empty ah: %#v", decoded.Body[2])
	}

	// Decoding with non-nil empty []int{} must reject wire FD indices instead of forging UnixFD(0).
	if _, err := dbus.DecodeMessageWithFDs(bytes.NewReader(wire.Bytes()), []int{}); err == nil {
		t.Fatal("expected DecodeMessageWithFDs with empty []int{} to reject FD indices")
	}
}
