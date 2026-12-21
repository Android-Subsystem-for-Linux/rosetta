//go:build linux || android

package boot

import (
	stdcontext "context"
	"errors"
	"path/filepath"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/bluetooth"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs"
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
	if _, serr := socket.New(taskOff, linux.AF_BLUETOOTH, linux.SOCK_RAW, bluetooth.BTProtoHCI); serr != syserr.ErrAddressFamilyNotSupported {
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
	fd, serr := socket.New(taskOn, linux.AF_BLUETOOTH, linux.SOCK_RAW, bluetooth.BTProtoHCI)
	if serr != nil {
		t.Fatalf("socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI) = %v", serr)
	}
	fd.DecRef(taskOn)
}

func TestBluetoothSingletonSelfHeal(t *testing.T) {
	sockPath := filepath.Join(t.TempDir(), "missing-bt.sock")
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version:     "1.0.2",
		Root:        &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{"dev.asl.bluetooth.socket": sockPath},
		Mounts:      []specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
	}
	healed := make(chan string, 1)
	r, err := NewWithOptions(
		bootProbePlatform{},
		spec,
		1,
		nil,
		assets.New(nil),
		t.TempDir(),
		Sources{Root: []decorfs.MountOptions{{Source: rootfs}}},
		RuntimeOptions{
			EnsureSingleton: func(_ stdcontext.Context, tradeKey string) error {
				select {
				case healed <- tradeKey:
				default:
				}
				return errors.New("test host unavailable")
			},
		},
	)
	if err != nil {
		t.Fatalf("NewWithOptions: %v", err)
	}
	defer r.Close()

	select {
	case got := <-healed:
		if got != SingletonTradeBluetooth {
			t.Fatalf("EnsureSingleton tradeKey = %q, want %q", got, SingletonTradeBluetooth)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for bluetooth EnsureSingleton self-heal")
	}
}
