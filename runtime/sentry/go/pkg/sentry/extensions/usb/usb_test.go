//go:build linux || android

package usb

import (
	"bytes"
	"encoding/binary"
	"strings"
	"testing"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

func TestUAPIIoctlNumbersMatchLinuxLP64(t *testing.T) {
	// Verified directly against Linux include/uapi/linux/usbdevice_fs.h on LP64 (arm64 / x86_64).
	cases := []struct {
		name string
		got  uint32
		want uint32
	}{
		{"USBDEVFS_CONTROL", usbdevfsControl, 0xc0185500},
		{"USBDEVFS_BULK", usbdevfsBulk, 0xc0185502},
		{"USBDEVFS_RESETEP", usbdevfsResetEP, 0x80045503},
		{"USBDEVFS_SETINTERFACE", usbdevfsSetInterface, 0x80085504},
		{"USBDEVFS_SETCONFIGURATION", usbdevfsSetConfiguration, 0x80045505},
		{"USBDEVFS_GETDRIVER", usbdevfsGetDriver, 0x41045508},
		{"USBDEVFS_SUBMITURB", usbdevfsSubmitURB, 0x8038550a},
		{"USBDEVFS_DISCARDURB", usbdevfsDiscardURB, 0x0000550b},
		{"USBDEVFS_REAPURB", usbdevfsReapURB, 0x4008550c},
		{"USBDEVFS_REAPURBNDELAY", usbdevfsReapURBNDelay, 0x4008550d},
		{"USBDEVFS_DISCSIGNAL", usbdevfsDiscSignal, 0x8010550e},
		{"USBDEVFS_CLAIMINTERFACE", usbdevfsClaimInterface, 0x8004550f},
		{"USBDEVFS_RELEASEINTERFACE", usbdevfsReleaseInterface, 0x80045510},
		{"USBDEVFS_CONNECTINFO", usbdevfsConnectInfo, 0x40085511},
		{"USBDEVFS_IOCTL", usbdevfsIoctl, 0xc0105512},
		{"USBDEVFS_HUB_PORTINFO", usbdevfsHubPortInfo, 0x80805513},
		{"USBDEVFS_RESET", usbdevfsReset, 0x00005514},
		{"USBDEVFS_CLEAR_HALT", usbdevfsClearHalt, 0x80045515},
		{"USBDEVFS_DISCONNECT", usbdevfsDisconnect, 0x00005516},
		{"USBDEVFS_CONNECT", usbdevfsConnect, 0x00005517},
		{"USBDEVFS_CLAIM_PORT", usbdevfsClaimPort, 0x80045518},
		{"USBDEVFS_RELEASE_PORT", usbdevfsReleasePort, 0x80045519},
		{"USBDEVFS_GET_CAPABILITIES", usbdevfsGetCapabilities, 0x8004551a},
		{"USBDEVFS_DISCONNECT_CLAIM", usbdevfsDisconnectClaim, 0x8108551b},
		{"USBDEVFS_ALLOC_STREAMS", usbdevfsAllocStreams, 0x8008551c},
		{"USBDEVFS_FREE_STREAMS", usbdevfsFreeStreams, 0x8008551d},
		{"USBDEVFS_DROP_PRIVILEGES", usbdevfsDropPrivileges, 0x4004551e},
		{"USBDEVFS_GET_SPEED", usbdevfsGetSpeed, 0x0000551f},
		{"USBDEVFS_FORBID_SUSPEND", usbdevfsForbidSuspend, 0x00005521},
		{"USBDEVFS_ALLOW_SUSPEND", usbdevfsAllowSuspend, 0x00005522},
		{"USBDEVFS_WAIT_FOR_RESUME", usbdevfsWaitForResume, 0x00005523},
	}
	for _, tc := range cases {
		if tc.got != tc.want {
			t.Errorf("%s = 0x%08x, want 0x%08x", tc.name, tc.got, tc.want)
		}
	}
	if supportedCapsMask&capMmap != 0 {
		t.Fatalf("supportedCapsMask must clear USBDEVFS_CAP_MMAP")
	}
	if supportedCapsMask&capSuspend != 0 {
		t.Fatalf("supportedCapsMask must clear USBDEVFS_CAP_SUSPEND")
	}
	if sz, ok := isConnInfoExIoctl(0x80185520); !ok || sz != 24 {
		t.Fatalf("isConnInfoExIoctl(0x80185520) = (%d, %v), want (24, true)", sz, ok)
	}
}

func TestURBPoolAllocReuseAndCap(t *testing.T) {
	pool := newURBPool(32 * 1024)
	defer pool.destroy()

	b1, err := pool.alloc(0, 512)
	if err != nil {
		t.Fatalf("alloc 512B: %v", err)
	}
	if b1.urbPtr == 0 || b1.payloadPtr() == 0 {
		t.Fatalf("expected non-zero off-heap pointers")
	}
	if b1.payloadPtr()%16 != 0 {
		t.Fatalf("payload pointer 0x%x not 16-byte aligned", b1.payloadPtr())
	}
	// Exceeding the 32 KiB per-FD cap must fail with ENOMEM.
	if _, err := pool.alloc(0, 64*1024); err == nil {
		t.Fatalf("expected ENOMEM when exceeding cap")
	}
	firstPtr := b1.urbPtr
	pool.release(b1)

	b2, err := pool.alloc(0, 1024)
	if err != nil {
		t.Fatalf("re-alloc from bucket: %v", err)
	}
	if b2.urbPtr != firstPtr {
		t.Fatalf("expected bucket reuse (got 0x%x, want 0x%x)", b2.urbPtr, firstPtr)
	}
	pool.release(b2)
}

func TestSysfsDynamicProvidersAndPerEntryInvalidation(t *testing.T) {
	hub := NewHub(nil, "", nil)
	defer hub.Close()

	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	if custom.Devices["platform"].Dirs[platformUsbNodeName] == nil {
		t.Fatalf("missing /sys/devices/platform/asl-usb")
	}
	if custom.DevCharProvider == nil {
		t.Fatalf("missing DevCharProvider")
	}

	d1 := &usbDeviceRecord{
		deviceID:          1,
		busNum:            1,
		devNum:            2,
		portNum:           1,
		vendorID:          0x0483,
		productID:         0x3748,
		bcdDevice:         0x0100,
		bcdUSB:            0x0200,
		maxPacketSize0:    64,
		numConfigurations: 1,
		activeConfig:      1,
		speedCode:         speedHigh,
		manufacturer:      "STMicro",
		product:           "ST-Link",
		rawDescriptors:    rootHubDescriptors(1, false),
		interfaces: []usbIfaceRecord{{
			configValue:   1,
			ifaceNumber:   0,
			ifaceClass:    0xff,
			ifaceSubclass: 0xff,
			ifaceProtocol: 0xff,
			numEndpoints:  2,
		}},
	}
	d2 := &usbDeviceRecord{
		deviceID:          2,
		busNum:            1,
		devNum:            3,
		portNum:           2,
		vendorID:          0x1050,
		productID:         0x0407,
		bcdDevice:         0x0524,
		bcdUSB:            0x0200,
		maxPacketSize0:    64,
		numConfigurations: 1,
		activeConfig:      1,
		speedCode:         speedFull,
		rawDescriptors:    rootHubDescriptors(1, false),
	}

	hub.applyDeviceUpsert(d1, false)
	ctx := context.Background()

	platProv := custom.Devices["platform"].Dirs[platformUsbNodeName].DynamicProvider
	usb1Ent, ok := platProv.Lookup(ctx, "usb1")
	if !ok || usb1Ent.Kind != sys.DynamicEntryDir {
		t.Fatalf("expected usb1 dir under asl-usb")
	}
	d1Ent, ok := usb1Ent.Dir.Lookup(ctx, "1-1")
	if !ok {
		t.Fatalf("expected 1-1 under usb1")
	}

	// Adding sibling 1-2 must NOT invalidate usb1 or 1-1 generations.
	hub.applyDeviceUpsert(d2, false)
	if !platProv.EntryValid("usb1", usb1Ent.Gen) {
		t.Fatalf("adding sibling device invalidated usb1 generation")
	}
	if !usb1Ent.Dir.EntryValid("1-1", d1Ent.Gen) {
		t.Fatalf("adding sibling device invalidated surviving 1-1 generation")
	}

	// Verify descriptors binary file & udev formatting.
	descEnt, ok := d1Ent.Dir.Lookup(ctx, "descriptors")
	if !ok {
		t.Fatalf("missing 1-1/descriptors")
	}
	var descBuf bytes.Buffer
	if err := descEnt.Content(ctx, &descBuf); err != nil {
		t.Fatalf("read descriptors: %v", err)
	}
	if descBuf.Len() < 18 || binary.LittleEndian.Uint16(descBuf.Bytes()[2:4]) != 0x0200 {
		t.Fatalf("unexpected descriptors payload len=%d", descBuf.Len())
	}

	udev := hub.UdevEntries()
	entry := udev["c189:1"]
	if !strings.Contains(entry, "E:ID_VENDOR_ID=0483\n") || !strings.Contains(entry, "E:ID_USB_INTERFACES=:ffffff:\n") {
		t.Fatalf("unexpected udev entry:\n%s", entry)
	}

	// Removing 1-2 invalidates 1-2 in /sys/dev/char but keeps 1-1 valid.
	char1, ok := custom.DevCharProvider.Lookup(ctx, "189:1")
	if !ok {
		t.Fatalf("missing /sys/dev/char/189:1")
	}
	char2, ok := custom.DevCharProvider.Lookup(ctx, "189:2")
	if !ok {
		t.Fatalf("missing /sys/dev/char/189:2")
	}
	hub.applyDeviceRemove(2, false)
	if custom.DevCharProvider.EntryValid("189:2", char2.Gen) {
		t.Fatalf("removed 189:2 must be invalid")
	}
	if !custom.DevCharProvider.EntryValid("189:1", char1.Gen) {
		t.Fatalf("surviving 189:1 must stay valid")
	}

	// updateOpenedDevice must NOT resurrect an already-removed device.
	hub.updateOpenedDevice(d2)
	if _, ok := hub.getDevice(2); ok {
		t.Fatalf("updateOpenedDevice resurrected detached device 2")
	}

	// Verify USB version formatting matches Linux "%2d.%02d\n" (single leading space for 2.00).
	if got := formatUSBVersion(0x0200); got != " 2.00\n" {
		t.Fatalf("formatUSBVersion(0x0200) = %q, want %q", got, " 2.00\\n")
	}
	if got := formatUSBVersion(0x0320); got != " 3.20\n" {
		t.Fatalf("formatUSBVersion(0x0320) = %q, want %q", got, " 3.20\\n")
	}

	// Verify fast-path EntryValid on bus/usb/devices and interface directories.
	busDevs := custom.Bus["usb"].Dirs["devices"].DynamicProvider
	ifEnt, ok := busDevs.Lookup(ctx, "1-1:1.0")
	if !ok || !busDevs.EntryValid("1-1:1.0", ifEnt.Gen) {
		t.Fatalf("expected valid 1-1:1.0 symlink under /sys/bus/usb/devices")
	}
	if dirEnt, ok := d1Ent.Dir.Lookup(ctx, "1-1:1.0"); !ok || !d1Ent.Dir.EntryValid("1-1:1.0", dirEnt.Gen) {
		t.Fatalf("expected valid 1-1:1.0 directory under 1-1")
	} else if modaliasEnt, ok := dirEnt.Dir.Lookup(ctx, "modalias"); !ok || !dirEnt.Dir.EntryValid("modalias", modaliasEnt.Gen) {
		t.Fatalf("expected valid modalias file under 1-1:1.0")
	}
}
