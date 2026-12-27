//go:build linux || android

package boot

import (
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/usb"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func TestUSBSysfsIsolationAndCheckpointRejection(t *testing.T) {
	// Without dev.asl.usb=true, /sys/bus/usb must not exist.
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

	// With dev.asl.usb=true, /sys/bus/usb/devices, /sys/devices/platform/asl-usb,
	// and /run/udev/control exist even when zero USB devices are attached, and
	// checkpoint/restore are rejected.
	rOn, ctxOn, rootOn, _ := stageTestRuntime(
		t,
		"usb-enabled",
		map[string]string{"dev.asl.usb": "true"},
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
		kernelOptions{usbEnabled: true},
	); err == nil {
		t.Fatal("expected restore to be rejected when usbEnabled=true")
	}
}

func TestUSBInvalidAnnotationAndInitialDevices(t *testing.T) {
	rootfs := t.TempDir()
	badSpec := &specs.Spec{
		Version:     "1.0.2",
		Root:        &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{"dev.asl.usb": "yes"},
		Mounts:      []specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
	}
	if _, err := NewWithOptions(
		bootProbePlatform{},
		badSpec,
		1,
		nil,
		testCoreResources(t),
		t.TempDir(),
		Sources{Root: []decorfs.MountOptions{{Source: rootfs}}},
		RuntimeOptions{},
	); err == nil {
		t.Fatal("expected invalid dev.asl.usb annotation to be rejected")
	}

	spec := &specs.Spec{
		Version:     "1.0.2",
		Root:        &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{"dev.asl.usb": "true"},
		Mounts:      []specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
	}
	r, err := NewWithOptions(
		bootProbePlatform{},
		spec,
		1,
		nil,
		testCoreResources(t),
		t.TempDir(),
		Sources{Root: []decorfs.MountOptions{{Source: rootfs}}},
		RuntimeOptions{
			InitialUSBDevices: []usb.DeviceSnapshot{{
				DeviceID:  1001,
				BusNum:    1,
				DevNum:    2,
				VendorID:  0x0483,
				ProductID: 0x3748,
				BcdUSB:    0x0200,
			}},
		},
	)
	if err != nil {
		t.Fatalf("NewWithOptions: %v", err)
	}
	defer r.Close()
	if r.USBHub() == nil {
		t.Fatal("expected non-nil USBHub when dev.asl.usb=true")
	}
	if _, ok := r.USBHub().UdevEntries()["c189:1"]; !ok {
		t.Fatal("expected initial USB device udev entry c189:1 before init")
	}
}

type usbConflictCharDevice struct{}

func (usbConflictCharDevice) Open(context.Context, *vfs.Mount, *vfs.Dentry, vfs.OpenOptions) (*vfs.FileDescription, error) {
	return nil, linuxerr.EBUSY
}

func assertPathENOENT(t *testing.T, ctx context.Context, r *Runtime, root vfs.VirtualDentry, path string) {
	t.Helper()
	if vd, err := r.Kernel.VFS().GetDentryAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse(path),
	}, &vfs.GetDentryOptions{}); err == nil {
		vd.DecRef(ctx)
		t.Fatalf("expected %s to be absent", path)
	} else if !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("expected ENOENT for %s, got %v", path, err)
	}
}

func TestUSBRegisterVFSNodeFailureRollsBackWithoutGhostNode(t *testing.T) {
	r, ctx, root, _ := stageTestRuntime(
		t,
		"usb-register-conflict",
		map[string]string{"dev.asl.usb": "true"},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)
	vfsObj := r.Kernel.VFS()
	snap := usb.DeviceSnapshot{
		DeviceID:  2001,
		BusNum:    1,
		DevNum:    2,
		VendorID:  0x0483,
		ProductID: 0x3748,
		BcdUSB:    0x0200,
	}

	// 1. Bus root-hub minor conflict (bus 1 dev 1 -> minor 0): roll back without creating nodes.
	busConflict := &usbConflictCharDevice{}
	if err := vfsObj.RegisterDevice(vfs.CharDevice, usb.CharMajor, 0, busConflict, &vfs.RegisterDeviceOptions{
		GroupName: "usb_conflict",
	}); err != nil {
		t.Fatalf("register bus conflict: %v", err)
	}
	r.USBHub().OnDeviceAttached(snap)
	if _, ok := r.USBHub().UdevEntries()["c189:1"]; ok {
		t.Fatal("expected failed bus registration to roll back udev entry c189:1")
	}
	assertPathENOENT(t, ctx, r, root, "/dev/bus/usb/001/001")
	assertPathENOENT(t, ctx, r, root, "/dev/bus/usb/001/002")
	assertPathENOENT(t, ctx, r, root, "/run/udev/data/c189:1")
	vfsObj.UnregisterDevice(vfs.CharDevice, usb.CharMajor, 0, busConflict)

	// 2. Device minor conflict (bus 1 dev 2 -> minor 1) after new bus succeeds:
	//    unregister bus minor 0 and roll back device/slot state with no ghost nodes.
	devConflict := &usbConflictCharDevice{}
	if err := vfsObj.RegisterDevice(vfs.CharDevice, usb.CharMajor, 1, devConflict, &vfs.RegisterDeviceOptions{
		GroupName: "usb_conflict",
	}); err != nil {
		t.Fatalf("register dev conflict: %v", err)
	}
	r.USBHub().OnDeviceAttached(snap)
	if _, ok := r.USBHub().UdevEntries()["c189:1"]; ok {
		t.Fatal("expected failed dev registration to roll back udev entry c189:1")
	}
	assertPathENOENT(t, ctx, r, root, "/dev/bus/usb/001/001")
	assertPathENOENT(t, ctx, r, root, "/dev/bus/usb/001/002")
	assertPathENOENT(t, ctx, r, root, "/run/udev/data/c189:1")
	vfsObj.UnregisterDevice(vfs.CharDevice, usb.CharMajor, 1, devConflict)

	// 3. After conflict clears, re-attaching the same (bus=1, dev=2) succeeds cleanly.
	r.USBHub().OnDeviceAttached(snap)
	if _, ok := r.USBHub().UdevEntries()["c189:1"]; !ok {
		t.Fatal("expected re-attach after conflict removal to populate udev entry c189:1")
	}
	for _, p := range []string{"/dev/bus/usb/001/001", "/dev/bus/usb/001/002", "/run/udev/data/c189:1"} {
		vd, err := vfsObj.GetDentryAt(ctx, r.RootCreds, &vfs.PathOperation{
			Root:  root,
			Start: root,
			Path:  fspath.Parse(p),
		}, &vfs.GetDentryOptions{})
		if err != nil {
			t.Fatalf("expected %s after successful re-attach: %v", p, err)
		}
		vd.DecRef(ctx)
	}
}
