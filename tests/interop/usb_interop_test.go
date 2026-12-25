//go:build linux

package interop_test

import (
	"bytes"
	"encoding/binary"
	"errors"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/usb"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	usbInteropRunfile = "_main/runtime/usb/rust/usb_interop_server"

	usbIoctlReset           = 0x00005514
	usbIoctlGetCapabilities = 0x8004551a
	usbIoctlGetSpeed        = 0x0000551f
	usbIoctlConnInfoEx24    = 0x80185520
)

func TestUsbInteropEndToEnd(t *testing.T) {
	sockPath := filepath.Join(shortSockDir(t, "rust-usb"), "usb.sock")
	srv := startRustServer(t, usbInteropRunfile, sockPath, "QUIT\n")

	var hub *usb.Hub
	env := newInteropEnv(t, func(k *kernel.Kernel) error {
		hub = usb.NewHub(k, sockPath, nil)
		return nil
	})
	defer hub.Close()

	// Verify initial device 1001 (bus 1, dev 2) was discovered before init.
	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	busDevs := custom.Bus["usb"].Dirs["devices"].DynamicProvider
	if _, ok := busDevs.Lookup(env.task, "1-1"); !ok {
		t.Fatalf("missing initial /sys/bus/usb/devices/1-1")
	}
	if _, ok := custom.DevCharProvider.Lookup(env.task, "189:1"); !ok {
		t.Fatalf("missing initial /sys/dev/char/189:1")
	}

	// Open /bus/usb/001/002 O_RDONLY on devtmpfs root: must succeed without UsbManager permission.
	ctx := env.kernel.SupervisorContext()
	roFD, err := env.kernel.VFS().OpenAt(ctx, env.creds, &vfs.PathOperation{
		Root:  env.root,
		Start: env.root,
		Path:  fspath.Parse("/bus/usb/001/002"),
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatalf("open O_RDONLY /bus/usb/001/002: %v", err)
	}
	defer roFD.DecRef(env.task)

	descBuf := make([]byte, 256)
	n, err := roFD.Read(env.task, usermem.BytesIOSequence(descBuf), vfs.ReadOptions{})
	if err != nil || n < 18 {
		t.Fatalf("O_RDONLY Read descriptors = (%d, %v)", n, err)
	}
	if vid := binary.LittleEndian.Uint16(descBuf[8:10]); vid != 0x0483 {
		t.Fatalf("descriptor idVendor = 0x%04x, want 0x0483", vid)
	}

	mem := &usermem.BytesIO{Bytes: make([]byte, 256)}
	if err := invokeIoctl(t, env.task, roFD, mem, usbIoctlGetCapabilities, hostarch.Addr(16)); err != nil {
		t.Fatalf("USBDEVFS_GET_CAPABILITIES: %v", err)
	}
	caps := binary.LittleEndian.Uint32(mem.Bytes[16:20])
	if caps&(0x20|0x100) != 0 {
		t.Fatalf("capabilities 0x%x must mask MMAP and SUSPEND", caps)
	}
	if err := invokeIoctl(t, env.task, roFD, mem, usbIoctlConnInfoEx24, hostarch.Addr(32)); err != nil {
		t.Fatalf("USBDEVFS_CONNINFO_EX: %v", err)
	}
	if bus := binary.LittleEndian.Uint32(mem.Bytes[36:40]); bus != 1 {
		t.Fatalf("CONNINFO_EX busnum = %d, want 1", bus)
	}
	if err := invokeIoctl(t, env.task, roFD, mem, usbIoctlReset, 0); !errors.Is(err, linuxerr.EPERM) {
		t.Fatalf("USBDEVFS_RESET on O_RDONLY = %v, want EPERM", err)
	}

	// Start hotplug watch loop.
	hub.Start(env.creds, env.mns)

	// O_RDWR open invokes Rust OpenDevice(1001, true) with SCM_RIGHTS memfd and caches hardware serial.
	rwFD := env.openDev(t, "/bus/usb/001/002")
	defer rwFD.DecRef(env.task)

	platUSB1, ok := custom.Devices["platform"].Dirs["asl-usb"].DynamicProvider.Lookup(env.task, "usb1")
	if !ok {
		t.Fatalf("missing usb1")
	}
	dev11, ok := platUSB1.Dir.Lookup(env.task, "1-1")
	if !ok {
		t.Fatalf("missing 1-1")
	}
	serialEnt, ok := dev11.Dir.Lookup(env.task, "serial")
	if !ok {
		t.Fatalf("expected serial sysfs entry after O_RDWR open")
	}
	var serialBuf bytes.Buffer
	if err := serialEnt.Content(env.task, &serialBuf); err != nil {
		t.Fatalf("read serial: %v", err)
	}
	if serialBuf.String() != "SN-1001\n" {
		t.Fatalf("serial = %q, want SN-1001\\n", serialBuf.String())
	}

	// Hotplug ATTACH device 1002 (bus 1, dev 3) -> verify dynamic sysfs & udev update.
	srv.sendCmd(t, "ATTACH 1002 1 3\n")
	if reply := strings.TrimSpace(srv.readLine(t)); reply != "OK" {
		t.Fatalf("ATTACH reply = %q", reply)
	}
	deadline := time.Now().Add(3 * time.Second)
	for {
		if _, ok := busDevs.Lookup(env.task, "1-2"); ok {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("timed out waiting for hotplugged 1-2 in /sys/bus/usb/devices")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if _, ok := hub.UdevEntries()["c189:2"]; !ok {
		t.Fatal("missing udev entry c189:2 after ATTACH")
	}

	// Hotplug permission-denied device 999 -> O_RDWR open must map to EACCES.
	srv.sendCmd(t, "ATTACH 999 1 4\n")
	if reply := strings.TrimSpace(srv.readLine(t)); reply != "OK" {
		t.Fatalf("ATTACH 999 reply = %q", reply)
	}
	deadline = time.Now().Add(3 * time.Second)
	for {
		if _, ok := busDevs.Lookup(env.task, "1-3"); ok {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("timed out waiting for hotplugged 1-3")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if deniedFD, err := env.kernel.VFS().OpenAt(ctx, env.creds, &vfs.PathOperation{
		Root:  env.root,
		Start: env.root,
		Path:  fspath.Parse("/bus/usb/001/004"),
	}, &vfs.OpenOptions{Flags: linux.O_RDWR}); !errors.Is(err, linuxerr.EACCES) {
		if deniedFD != nil {
			deniedFD.DecRef(env.task)
		}
		t.Fatalf("O_RDWR open on denied device = %v, want EACCES", err)
	}

	// Hotplug DETACH 1002 -> 1-2 disappears while 1-1 stays intact.
	srv.sendCmd(t, "DETACH 1002\n")
	if reply := strings.TrimSpace(srv.readLine(t)); reply != "OK" {
		t.Fatalf("DETACH reply = %q", reply)
	}
	deadline = time.Now().Add(3 * time.Second)
	for {
		if _, ok := busDevs.Lookup(env.task, "1-2"); !ok {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("timed out waiting for 1-2 removal")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if _, ok := busDevs.Lookup(env.task, "1-1"); !ok {
		t.Fatal("1-1 unexpectedly disappeared after detaching 1-2")
	}
}
