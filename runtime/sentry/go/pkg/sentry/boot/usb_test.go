//go:build linux || android

package boot

import (
	stdcontext "context"
	"errors"
	"path/filepath"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func TestUSBSysfsIsolationAndCheckpointRejection(t *testing.T) {
	// Without dev.asl.usb.socket, /sys/bus/usb must not exist.
	rOff, ctxOff, rootOff, _ := stageTestRuntime(
		t,
		"usb-disabled",
		nil,
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)
	if vd, err := rOff.Kernel.VFS().GetDentryAt(ctxOff, rOff.RootCreds, &vfs.PathOperation{
		Root:  rootOff,
		Start: rootOff,
		Path:  fspath.Parse("/sys/bus/usb"),
	}, &vfs.GetDentryOptions{}); err == nil {
		vd.DecRef(ctxOff)
		t.Fatal("expected /sys/bus/usb to be absent when USB is disabled")
	}

	// With dev.asl.usb.socket, /sys/bus/usb/devices, /sys/devices/platform/asl-usb,
	// and /run/udev/control exist even when zero USB devices are attached, and
	// checkpoint/restore are rejected.
	sockPath := filepath.Join(t.TempDir(), "usb.sock")
	rOn, ctxOn, rootOn, _ := stageTestRuntime(
		t,
		"usb-enabled",
		map[string]string{"dev.asl.usb.socket": sockPath},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)
	for _, p := range []string{"/sys/bus/usb/devices", "/sys/devices/platform/asl-usb", "/run/udev/control"} {
		vd, err := rOn.Kernel.VFS().GetDentryAt(ctxOn, rOn.RootCreds, &vfs.PathOperation{
			Root:  rootOn,
			Start: rootOn,
			Path:  fspath.Parse(p),
		}, &vfs.GetDentryOptions{})
		if err != nil {
			t.Fatalf("expected %s to exist when USB enabled: %v", p, err)
		}
		vd.DecRef(ctxOn)
	}

	if err := rOn.devices.validateCheckpoint(rOn.Spec); err == nil {
		t.Fatal("expected checkpoint to be rejected for USB-enabled container")
	}
	if err := validateRestoreDevices(
		&specs.Spec{Annotations: map[string]string{"dev.asl.usb": "true"}},
		kernelOptions{},
	); err == nil {
		t.Fatal("expected restore to be rejected for dev.asl.usb=true")
	}
	if err := validateRestoreDevices(
		&specs.Spec{},
		kernelOptions{usbSocket: sockPath},
	); err == nil {
		t.Fatal("expected restore to be rejected for dev.asl.usb.socket")
	}
}

func TestUSBSingletonSelfHeal(t *testing.T) {
	sockPath := filepath.Join(t.TempDir(), "missing-usb.sock")
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version:     "1.0.2",
		Root:        &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{"dev.asl.usb.socket": sockPath},
		Mounts:      []specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
	}
	healed := make(chan string, 1)
	r, err := NewWithOptions(
		bootProbePlatform{},
		spec,
		1,
		nil,
		testCoreResources(t),
		t.TempDir(),
		Sources{Root: []decorfs.MountOptions{{Source: rootfs}}},
		RuntimeOptions{
			EnsureSingleton: func(_ stdcontext.Context, roleKey string) error {
				select {
				case healed <- roleKey:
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
		if got != SingletonUSBRole {
			t.Fatalf("EnsureSingleton roleKey = %q, want %q", got, SingletonUSBRole)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for usb EnsureSingleton self-heal")
	}
}
