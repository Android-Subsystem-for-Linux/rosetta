//go:build linux || android

package usb

import (
	"bytes"
	stdctx "context"
	"encoding/binary"
	"errors"
	"strings"
	"sync/atomic"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/memutil"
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

func TestDescriptorSynthesisParsingAndInterfaceDedup(t *testing.T) {
	snap := DeviceSnapshot{
		DeviceID:       1001,
		BusNum:         1,
		DevNum:         2,
		VendorID:       0x0483,
		ProductID:      0x3748,
		BcdUSB:         0x0200,
		DeviceClass:    0x00,
		DeviceSubclass: 0x00,
		DeviceProtocol: 0x00,
		Manufacturer:   "STMicro",
		Product:        "ST-Link",
		Configs: []ConfigSnapshot{{
			ConfigValue: 1,
			Attributes:  0x80,
			MaxPowerMa:  100,
			Interfaces: []InterfaceSnapshot{
				{
					IfaceNumber:   0,
					AltSetting:    1,
					IfaceClass:    0xff,
					IfaceSubclass: 0xff,
					IfaceProtocol: 0xff,
					Endpoints: []EndpointSnapshot{
						{Address: 0x81, Attributes: 0x02, MaxPacketSize: 64, Interval: 0},
					},
				},
				{
					IfaceNumber:   0,
					AltSetting:    0,
					IfaceClass:    0xff,
					IfaceSubclass: 0xff,
					IfaceProtocol: 0xff,
					Endpoints: []EndpointSnapshot{
						{Address: 0x81, Attributes: 0x02, MaxPacketSize: 64, Interval: 0},
						{Address: 0x02, Attributes: 0x02, MaxPacketSize: 64, Interval: 0},
					},
				},
			},
		}},
	}

	raw := SynthesizeRawDescriptors(snap)
	parsed, ok := ParseRawDescriptors(raw)
	if !ok {
		t.Fatalf("ParseRawDescriptors rejected synthesized blob (len=%d)", len(raw))
	}
	if parsed.vendorID != 0x0483 || parsed.productID != 0x3748 || parsed.bcdUSB != 0x0200 {
		t.Fatalf("unexpected parsed IDs: %+v", parsed)
	}
	if parsed.maxPacketSize0 != 64 || parsed.numConfigurations != 1 || parsed.firstConfigValue != 1 {
		t.Fatalf("unexpected parsed config fields: %+v", parsed)
	}
	ifaces := ExtractActiveInterfaces(snap, 1)
	if len(ifaces) != 1 || ifaces[0].altSetting != 0 || ifaces[0].numEndpoints != 2 {
		t.Fatalf("expected alt 0 deduplicated interface with 2 endpoints, got %+v", ifaces)
	}
	if InferSpeedFromBcdUSB(0x0320) != speedSuperPlus || DefaultMaxPacketSize0(0x0300) != 9 {
		t.Fatalf("unexpected USB 3.x inference")
	}
}

func TestSysfsDynamicProvidersSlotReuseAndInvariants(t *testing.T) {
	hub := NewHub(nil, nil, nil)
	defer hub.Close()

	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	if custom.Devices["platform"].Dirs[platformUsbNodeName] == nil {
		t.Fatalf("missing /sys/devices/platform/asl-usb")
	}
	if custom.DevCharProvider == nil {
		t.Fatalf("missing DevCharProvider")
	}

	d1 := DeviceSnapshot{
		DeviceID:     1,
		BusNum:       1,
		DevNum:       2,
		VendorID:     0x0483,
		ProductID:    0x3748,
		BcdUSB:       0x0200,
		Manufacturer: "STMicro",
		Product:      "ST-Link",
		Configs: []ConfigSnapshot{{
			ConfigValue: 1,
			Attributes:  0x80,
			MaxPowerMa:  100,
			Interfaces: []InterfaceSnapshot{{
				IfaceNumber:   0,
				IfaceClass:    0xff,
				IfaceSubclass: 0xff,
				IfaceProtocol: 0xff,
				Endpoints: []EndpointSnapshot{
					{Address: 0x81, Attributes: 0x02, MaxPacketSize: 64},
					{Address: 0x02, Attributes: 0x02, MaxPacketSize: 64},
				},
			}},
		}},
	}
	d2 := DeviceSnapshot{
		DeviceID:  2,
		BusNum:    1,
		DevNum:    3,
		VendorID:  0x1050,
		ProductID: 0x0407,
		BcdUSB:    0x0110,
	}

	hub.OnDeviceAttached(d1)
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
	hub.OnDeviceAttached(d2)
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

	// Enrich d1 with hardware descriptors/serial/speed; duplicate OnDeviceAttached
	// must preserve the enriched hardware fields and allocated slot.
	hwDesc := append([]byte(nil), descBuf.Bytes()...)
	binary.LittleEndian.PutUint16(hwDesc[12:14], 0x0524) // bcdDevice = 05.24
	if !hub.enrichFromOpen(1, hwDesc, "SN-HW-1", speedSuper) {
		t.Fatalf("enrichFromOpen failed for attached device 1")
	}
	hub.OnDeviceAttached(d1)
	rec1, ok := hub.getDevice(1)
	if !ok {
		t.Fatalf("missing device 1 after duplicate attach")
	}
	if rec1.serial != "SN-HW-1" || rec1.bcdDevice != 0x0524 || rec1.speedCode != speedSuper || !rec1.hasPermission {
		t.Fatalf("duplicate OnDeviceAttached clobbered enriched metadata: %+v", rec1)
	}

	// Removing 1-2 invalidates 1-2 in /sys/dev/char, keeps 1-1 valid, and frees slot 1-2.
	char1, ok := custom.DevCharProvider.Lookup(ctx, "189:1")
	if !ok {
		t.Fatalf("missing /sys/dev/char/189:1")
	}
	char2, ok := custom.DevCharProvider.Lookup(ctx, "189:2")
	if !ok {
		t.Fatalf("missing /sys/dev/char/189:2")
	}
	hub.OnDeviceDetached(2)
	if custom.DevCharProvider.EntryValid("189:2", char2.Gen) {
		t.Fatalf("removed 189:2 must be invalid")
	}
	if !custom.DevCharProvider.EntryValid("189:1", char1.Gen) {
		t.Fatalf("surviving 189:1 must stay valid")
	}

	// enrichFromOpen must NOT resurrect an already-removed device.
	if hub.enrichFromOpen(2, hwDesc, "SN-2", speedHigh) {
		t.Fatalf("enrichFromOpen resurrected detached device 2")
	}
	if _, ok := hub.getDevice(2); ok {
		t.Fatalf("detached device 2 reappeared after enrichFromOpen")
	}

	// Verify USB version formatting matches Linux "%2d.%02d\n".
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

type fakeUSBHost struct {
	openFn   func(ctx stdctx.Context, deviceID uint32, requestPermission bool) (OpenResult, error)
	releases atomic.Int32
}

func (f *fakeUSBHost) OpenDevice(ctx stdctx.Context, deviceID uint32, requestPermission bool) (OpenResult, error) {
	return f.openFn(ctx, deviceID, requestPermission)
}

func (f *fakeUSBHost) ReleaseLease() {
	f.releases.Add(1)
}

func TestOpenHostDeviceLifecycleDetachedAndClosedGuards(t *testing.T) {
	var hub *Hub
	host := &fakeUSBHost{}
	host.openFn = func(_ stdctx.Context, deviceID uint32, _ bool) (OpenResult, error) {
		switch deviceID {
		case 1001:
			fd, err := memutil.CreateMemFD("fake-usb-1001", linux.MFD_CLOEXEC)
			if err != nil {
				return OpenResult{FD: -1}, err
			}
			return OpenResult{FD: fd, Serial: "SN-1001"}, nil
		case 1002:
			// Simulate device detaching while the permission dialog was open.
			hub.OnDeviceDetached(1002)
			fd, err := memutil.CreateMemFD("fake-usb-1002", linux.MFD_CLOEXEC)
			if err != nil {
				return OpenResult{FD: -1}, err
			}
			return OpenResult{FD: fd, Serial: "SN-1002"}, nil
		default:
			return OpenResult{FD: -1}, linuxerr.EACCES
		}
	}

	hub = NewHub(nil, host, []DeviceSnapshot{
		{DeviceID: 1001, BusNum: 1, DevNum: 2, VendorID: 0x0483, ProductID: 0x3748, BcdUSB: 0x0200},
		{DeviceID: 1002, BusNum: 1, DevNum: 3, VendorID: 0x1050, ProductID: 0x0407, BcdUSB: 0x0200},
		{DeviceID: 999, BusNum: 1, DevNum: 4, VendorID: 0x1234, ProductID: 0x5678, BcdUSB: 0x0200},
	})

	// 1. Successful open enriches serial and hands back a valid FD.
	fd, err := hub.openHostDevice(stdctx.Background(), 1001, true)
	if err != nil || fd < 0 {
		t.Fatalf("openHostDevice(1001) = (%d, %v)", fd, err)
	}
	rec, ok := hub.getDevice(1001)
	if !ok || rec.serial != "SN-1001" || !rec.hasPermission {
		t.Fatalf("expected enriched serial SN-1001, got %+v (ok=%v)", rec, ok)
	}
	_ = unix.Close(fd)
	hub.releaseHostLease()
	if got := host.releases.Load(); got != 1 {
		t.Fatalf("releases after normal close = %d, want 1", got)
	}

	// 2. Permission denied returns EACCES without calling ReleaseLease.
	if deniedFD, err := hub.openHostDevice(stdctx.Background(), 999, true); !errors.Is(err, linuxerr.EACCES) || deniedFD >= 0 {
		t.Fatalf("openHostDevice(999) = (%d, %v), want (-1, EACCES)", deniedFD, err)
	}
	if got := host.releases.Load(); got != 1 {
		t.Fatalf("releases after denied open = %d, want 1", got)
	}

	// 3. Device detaching mid-open closes FD, releases lease once, and returns ENODEV.
	if detachedFD, err := hub.openHostDevice(stdctx.Background(), 1002, true); !errors.Is(err, linuxerr.ENODEV) || detachedFD >= 0 {
		t.Fatalf("openHostDevice(1002) = (%d, %v), want (-1, ENODEV)", detachedFD, err)
	}
	if got := host.releases.Load(); got != 2 {
		t.Fatalf("releases after detached-during-open = %d, want 2", got)
	}

	// 4. Close() prevents subsequent OnDeviceAttached / openHostDevice use-after-close.
	hub.Close()
	hub.OnDeviceAttached(DeviceSnapshot{DeviceID: 2000, BusNum: 1, DevNum: 5})
	if _, ok := hub.getDevice(2000); ok {
		t.Fatalf("OnDeviceAttached inserted device into closed Hub")
	}
	if closedFD, err := hub.openHostDevice(stdctx.Background(), 1001, true); !errors.Is(err, linuxerr.ENODEV) || closedFD >= 0 {
		t.Fatalf("openHostDevice on closed Hub = (%d, %v), want (-1, ENODEV)", closedFD, err)
	}
}
