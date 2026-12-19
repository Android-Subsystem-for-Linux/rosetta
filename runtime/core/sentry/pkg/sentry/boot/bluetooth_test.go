//go:build linux || android

package boot

import (
	"path/filepath"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/syserr"
)

func TestBluetoothSysfsAndKernelIsolation(t *testing.T) {
	// Without dev.asl.bluetooth.socket, AF_BLUETOOTH must fail with EAFNOSUPPORT
	// and /sys/class/bluetooth/hci0 must not exist.
	rOff, ctxOff, rootOff, taskOff := stageTestRuntime(
		t,
		"bt-disabled",
		nil,
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)
	if _, err := readGuestTextFile(ctxOff, rOff.Kernel.VFS(), rOff.RootCreds, rootOff, "/sys/class/bluetooth/hci0/name"); err == nil {
		t.Fatal("expected /sys/class/bluetooth/hci0 to be absent when bluetooth is disabled")
	}
	if _, serr := socket.New(taskOff, linux.AF_BLUETOOTH, linux.SOCK_RAW, linux.BTPROTO_HCI); serr != syserr.ErrAddressFamilyNotSupported {
		t.Fatalf("socket(AF_BLUETOOTH) when disabled = %v, want EAFNOSUPPORT", serr)
	}

	// With dev.asl.bluetooth.socket, /sys/class/bluetooth/hci0 is populated and
	// AF_BLUETOOTH sockets can be opened cleanly.
	sockPath := filepath.Join(t.TempDir(), "bt.sock")
	rOn, ctxOn, rootOn, taskOn := stageTestRuntime(
		t,
		"bt-enabled",
		map[string]string{"dev.asl.bluetooth.socket": sockPath},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)
	name, err := readGuestTextFile(ctxOn, rOn.Kernel.VFS(), rOn.RootCreds, rootOn, "/sys/class/bluetooth/hci0/name")
	if err != nil || name != "hci0\n" {
		t.Fatalf("/sys/class/bluetooth/hci0/name = %q, err=%v", name, err)
	}
	typ, err := readGuestTextFile(ctxOn, rOn.Kernel.VFS(), rOn.RootCreds, rootOn, "/sys/class/bluetooth/hci0/type")
	if err != nil || typ != "PRIMARY\n" {
		t.Fatalf("/sys/class/bluetooth/hci0/type = %q, err=%v", typ, err)
	}
	fd, serr := socket.New(taskOn, linux.AF_BLUETOOTH, linux.SOCK_RAW, linux.BTPROTO_HCI)
	if serr != nil {
		t.Fatalf("socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI) = %v", serr)
	}
	fd.DecRef(taskOn)
}
