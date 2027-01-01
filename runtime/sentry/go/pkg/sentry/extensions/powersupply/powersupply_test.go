//go:build linux || android

package powersupply

import (
	"bytes"
	"errors"
	"strings"
	"testing"
	"time"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

func readDynEntry(t *testing.T, ctx context.Context, prov sys.DynamicDirProvider, name string) string {
	t.Helper()
	ent, ok := prov.Lookup(ctx, name)
	if !ok {
		t.Fatalf("missing dynamic entry %q", name)
	}
	if ent.Kind != sys.DynamicEntryFile || ent.Content == nil {
		t.Fatalf("entry %q kind=%d is not a readable file", name, ent.Kind)
	}
	var buf bytes.Buffer
	if err := ent.Content(ctx, &buf); err != nil {
		t.Fatalf("read %q: %v", name, err)
	}
	return buf.String()
}

func TestEmptyHubAndNilSafety(t *testing.T) {
	var nilHub *Hub
	nilHub.LockForCheckpoint()
	nilHub.UnlockAfterCheckpoint()
	nilHub.Update(Snapshot{})
	nilHub.Close()
	if nilHub.HasSupplies() || len(nilHub.UdevEntries()) != 0 {
		t.Fatal("nil Hub reported supplies")
	}

	hub := NewHub(nil, Snapshot{})
	defer hub.Close()
	if hub.HasSupplies() {
		t.Fatal("empty Hub reported HasSupplies=true")
	}
	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	ctx := context.Background()
	if entries := custom.Devices["virtual"].Dirs["power_supply"].DynamicProvider.List(ctx); len(entries) != 0 {
		t.Fatalf("expected empty devices dir, got %d entries", len(entries))
	}
	if entries := custom.Class["power_supply"].DynamicProvider.List(ctx); len(entries) != 0 {
		t.Fatalf("expected empty class dir, got %d entries", len(entries))
	}
}

func fullTestSnapshot() Snapshot {
	return Snapshot{
		HasSystemSupply: true, HasBattery: true, ACOnline: true,
		Status: "Charging", HasCapacity: true, Capacity: 75,
		Health: "Good", Technology: "Li-ion",
		HasVoltage: true, VoltageUv: 4180000,
		HasCurrentNow: true, CurrentNowUa: -450000,
		HasCurrentAvg: true, CurrentAvgUa: 0,
		HasChargeNow: true, ChargeNowUah: 3100000,
		HasEnergyNow: true, EnergyNowUwh: 12000000,
		HasTemp: true, TempDeciC: -50,
		HasCycleCount: true, CycleCount: 0,
		HasTimeToFull: true, TimeToFullSec: 1800,
		Peripherals: []PeripheralBattery{
			{
				DeviceID: 7, Name: "DualSense\nWireless\x00Controller",
				VendorID: 0x054c, ProductID: 0x0ce6, Kind: "gamepad",
				Status: "Discharging", HasCapacity: true, Capacity: 60,
			},
			{
				DeviceID: 9, Name: "S Pen", VendorID: 0x04e8, ProductID: 0x1234,
				Kind: "stylus", Status: "Full", HasCapacity: false,
			},
		},
	}
}

func TestSysfsAttributesAndNegativeValues(t *testing.T) {
	hub := NewHub(nil, fullTestSnapshot())
	defer hub.Close()
	if !hub.HasSupplies() {
		t.Fatal("expected HasSupplies=true")
	}
	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	ctx := context.Background()
	devProv := custom.Devices["virtual"].Dirs["power_supply"].DynamicProvider
	clsProv := custom.Class["power_supply"].DynamicProvider

	for _, name := range []string{"AC", "BAT0", "hid-bat-7", "hid-bat-9"} {
		clsEnt, ok := clsProv.Lookup(ctx, name)
		if !ok || clsEnt.Kind != sys.DynamicEntrySymlink || clsEnt.Target != "../../devices/virtual/power_supply/"+name {
			t.Fatalf("class symlink %q = (%+v, %v)", name, clsEnt, ok)
		}
		devEnt, ok := devProv.Lookup(ctx, name)
		if !ok || devEnt.Kind != sys.DynamicEntryDir {
			t.Fatalf("device dir %q = (%+v, %v)", name, devEnt, ok)
		}
		subEnt, ok := devEnt.Dir.Lookup(ctx, "subsystem")
		if !ok || subEnt.Kind != sys.DynamicEntrySymlink || subEnt.Target != "../../../../class/power_supply" {
			t.Fatalf("%s/subsystem = (%+v, %v)", name, subEnt, ok)
		}
	}

	acEnt, _ := devProv.Lookup(ctx, "AC")
	for attr, want := range map[string]string{"type": "Mains\n", "scope": "System\n", "online": "1\n"} {
		if got := readDynEntry(t, ctx, acEnt.Dir, attr); got != want {
			t.Fatalf("AC/%s = %q, want %q", attr, got, want)
		}
	}

	batEnt, _ := devProv.Lookup(ctx, "BAT0")
	for attr, want := range map[string]string{
		"type": "Battery\n", "scope": "System\n", "present": "1\n",
		"status": "Charging\n", "capacity": "75\n", "capacity_level": "High\n",
		"health": "Good\n", "technology": "Li-ion\n", "voltage_now": "4180000\n",
		"current_now": "-450000\n", "current_avg": "0\n", "charge_now": "3100000\n",
		"energy_now": "12000000\n", "temp": "-50\n", "cycle_count": "0\n",
		"time_to_full_now": "1800\n",
	} {
		if got := readDynEntry(t, ctx, batEnt.Dir, attr); got != want {
			t.Fatalf("BAT0/%s = %q, want %q", attr, got, want)
		}
	}
}

func TestUeventAndUdevEncoding(t *testing.T) {
	hub := NewHub(nil, fullTestSnapshot())
	defer hub.Close()
	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	ctx := context.Background()
	devProv := custom.Devices["virtual"].Dirs["power_supply"].DynamicProvider

	batEnt, _ := devProv.Lookup(ctx, "BAT0")
	batUevent := readDynEntry(t, ctx, batEnt.Dir, "uevent")
	for _, wantLine := range []string{
		"DEVTYPE=power_supply\n", "POWER_SUPPLY_NAME=BAT0\n",
		"POWER_SUPPLY_TYPE=Battery\n", "POWER_SUPPLY_CURRENT_NOW=-450000\n",
		"POWER_SUPPLY_TEMP=-50\n", "POWER_SUPPLY_TIME_TO_FULL_NOW=1800\n",
	} {
		if !strings.Contains(batUevent, wantLine) {
			t.Fatalf("BAT0/uevent missing %q:\n%s", wantLine, batUevent)
		}
	}

	hid7Ent, _ := devProv.Lookup(ctx, "hid-bat-7")
	if got := readDynEntry(t, ctx, hid7Ent.Dir, "scope"); got != "Device\n" {
		t.Fatalf("hid-bat-7/scope = %q, want Device", got)
	}
	if got := readDynEntry(t, ctx, hid7Ent.Dir, "model_name"); got != "DualSenseWirelessController\n" {
		t.Fatalf("hid-bat-7/model_name = %q", got)
	}
	hid9Ent, _ := devProv.Lookup(ctx, "hid-bat-9")
	if _, ok := hid9Ent.Dir.Lookup(ctx, "capacity"); ok {
		t.Fatal("hid-bat-9 without HasCapacity unexpectedly exposed capacity")
	}

	udev := hub.UdevEntries()
	if got := udev["+power_supply:AC"]; !strings.Contains(got, "I:1000000\n") || !strings.Contains(got, "E:POWER_SUPPLY_TYPE=Mains\n") || !strings.Contains(got, "E:POWER_SUPPLY_SCOPE=System\n") {
		t.Fatalf("unexpected AC udev:\n%s", got)
	}
	padUdev := udev["+power_supply:hid-bat-7"]
	for _, wantLine := range []string{
		"I:1000000\n", "E:POWER_SUPPLY_SCOPE=Device\n", "E:ID_INPUT=1\n",
		"E:ID_INPUT_JOYSTICK=1\n", "E:ID_VENDOR_ID=054c\n",
		"E:ID_MODEL_ID=0ce6\n", "E:ID_MODEL=DualSenseWirelessController\n",
	} {
		if !strings.Contains(padUdev, wantLine) {
			t.Fatalf("hid-bat-7 udev missing %q:\n%s", wantLine, padUdev)
		}
	}
	penUdev := udev["+power_supply:hid-bat-9"]
	if !strings.Contains(penUdev, "E:ID_INPUT_TABLET=1\n") || !strings.Contains(penUdev, "E:ID_MODEL=S_Pen\n") {
		t.Fatalf("unexpected hid-bat-9 udev:\n%s", penUdev)
	}
}

func TestOptionalAttrDisappearance(t *testing.T) {
	initial := Snapshot{
		HasSystemSupply: true, HasBattery: true, ACOnline: true,
		Status: "Charging", HasCapacity: true, Capacity: 80,
		HasTimeToFull: true, TimeToFullSec: 900,
	}
	hub := NewHub(nil, initial)
	defer hub.Close()
	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	ctx := context.Background()
	devProv := custom.Devices["virtual"].Dirs["power_supply"].DynamicProvider

	batEnt, _ := devProv.Lookup(ctx, "BAT0")
	ttfEnt, ok := batEnt.Dir.Lookup(ctx, "time_to_full_now")
	if !ok {
		t.Fatal("missing BAT0/time_to_full_now while charging")
	}
	capEnt, _ := batEnt.Dir.Lookup(ctx, "capacity")

	// Unplugging drops time_to_full_now (EntryValid=false, open FD -> ENODATA)
	// while preserving BAT0 and capacity generation.
	hub.Update(Snapshot{
		HasSystemSupply: true, HasBattery: true, ACOnline: false,
		Status: "Discharging", HasCapacity: true, Capacity: 79,
		HasTimeToFull: true, TimeToFullSec: 900,
	})
	if !devProv.EntryValid("BAT0", batEnt.Gen) || !batEnt.Dir.EntryValid("capacity", capEnt.Gen) {
		t.Fatal("BAT0 or BAT0/capacity generation changed on status update")
	}
	var capBuf bytes.Buffer
	if err := capEnt.Content(ctx, &capBuf); err != nil || capBuf.String() != "79\n" {
		t.Fatalf("BAT0/capacity read = (%q, %v), want 79", capBuf.String(), err)
	}
	if batEnt.Dir.EntryValid("time_to_full_now", ttfEnt.Gen) {
		t.Fatal("BAT0/time_to_full_now remained valid after unplugging")
	}
	if _, ok := batEnt.Dir.Lookup(ctx, "time_to_full_now"); ok {
		t.Fatal("BAT0/time_to_full_now lookup succeeded when Discharging")
	}
	var ttfBuf bytes.Buffer
	if err := ttfEnt.Content(ctx, &ttfBuf); !errors.Is(err, linuxerr.ENODATA) {
		t.Fatalf("stale time_to_full_now FD err = %v, want ENODATA", err)
	}
}

func TestPeripheralGenerationInvalidationOnReplug(t *testing.T) {
	base := Snapshot{
		HasSystemSupply: true, HasBattery: true, Status: "Discharging",
		Peripherals: []PeripheralBattery{{
			DeviceID: 7, Name: "Gamepad", Kind: "gamepad",
			Status: "Discharging", HasCapacity: true, Capacity: 50,
		}},
	}
	hub := NewHub(nil, base)
	defer hub.Close()
	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	ctx := context.Background()
	devProv := custom.Devices["virtual"].Dirs["power_supply"].DynamicProvider

	hid7Ent, _ := devProv.Lookup(ctx, "hid-bat-7")
	hid7CapEnt, _ := hid7Ent.Dir.Lookup(ctx, "capacity")

	base.Peripherals = nil
	hub.Update(base)
	if devProv.EntryValid("hid-bat-7", hid7Ent.Gen) {
		t.Fatal("removed hid-bat-7 remained valid")
	}
	var hidBuf bytes.Buffer
	if err := hid7CapEnt.Content(ctx, &hidBuf); !errors.Is(err, linuxerr.ENODEV) {
		t.Fatalf("removed hid-bat-7/capacity FD err = %v, want ENODEV", err)
	}

	// Re-plugging same DeviceID=7 allocates a new generation; old FD/dentry stay dead.
	base.Peripherals = []PeripheralBattery{{
		DeviceID: 7, Name: "Gamepad", Kind: "gamepad",
		Status: "Charging", HasCapacity: true, Capacity: 92,
	}}
	hub.Update(base)
	if devProv.EntryValid("hid-bat-7", hid7Ent.Gen) {
		t.Fatal("old hid-bat-7 gen resurrected after replug")
	}
	hidBuf.Reset()
	if err := hid7CapEnt.Content(ctx, &hidBuf); !errors.Is(err, linuxerr.ENODEV) {
		t.Fatalf("old hid-bat-7/capacity FD resurrected after replug: err=%v", err)
	}
	newHid7, ok := devProv.Lookup(ctx, "hid-bat-7")
	if !ok || newHid7.Gen <= hid7Ent.Gen {
		t.Fatalf("replugged hid-bat-7 = (%+v, %v), want gen > %d", newHid7, ok, hid7Ent.Gen)
	}
	if got := readDynEntry(t, ctx, newHid7.Dir, "capacity"); got != "92\n" {
		t.Fatalf("new hid-bat-7/capacity = %q, want 92", got)
	}
}

func TestUeventThrottlingAndUdevChurnAvoidance(t *testing.T) {
	base := Snapshot{
		HasSystemSupply: true,
		HasBattery:      true,
		ACOnline:        true,
		Status:          "Charging",
		HasCapacity:     true,
		Capacity:        50,
		HasVoltage:      true,
		VoltageUv:       4000000,
		HasTemp:         true,
		TempDeciC:       300,
	}
	hub := NewHub(nil, base)
	defer hub.Close()
	t0 := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)

	// 1. First pure telemetry change emits change uevent but does NOT rewrite /run/udev.
	s1 := base
	s1.VoltageUv = 4050000
	udevOps, evOps := hub.diffAndCommitLocked(normalizeSnapshot(s1), true, t0)
	if len(udevOps) != 0 {
		t.Fatalf("telemetry change unexpectedly touched udev: %+v", udevOps)
	}
	if len(evOps) != 1 || evOps[0].action != "change" || evOps[0].node.name != "BAT0" {
		t.Fatalf("expected 1 BAT0 change uevent at t0, got %+v", evOps)
	}

	// 2. Pure telemetry change at t0+29s is throttled for uevent, yet sysfs reads the new value.
	s2 := s1
	s2.TempDeciC = 315
	udevOps, evOps = hub.diffAndCommitLocked(normalizeSnapshot(s2), true, t0.Add(29*time.Second))
	if len(udevOps) != 0 || len(evOps) != 0 {
		t.Fatalf("expected suppressed uevent at +29s, got udev=%+v ev=%+v", udevOps, evOps)
	}
	custom := &sys.CustomSysfs{}
	hub.PopulateSysfs(custom)
	batEnt, _ := custom.Devices["virtual"].Dirs["power_supply"].DynamicProvider.Lookup(context.Background(), "BAT0")
	if got := readDynEntry(t, context.Background(), batEnt.Dir, "temp"); got != "315\n" {
		t.Fatalf("BAT0/temp = %q, want 315", got)
	}

	// 3. Pure telemetry change at t0+30s emits change uevent again.
	s3 := s2
	s3.TempDeciC = 320
	_, evOps = hub.diffAndCommitLocked(normalizeSnapshot(s3), true, t0.Add(30*time.Second))
	if len(evOps) != 1 || evOps[0].action != "change" {
		t.Fatalf("expected BAT0 change uevent at +30s, got %+v", evOps)
	}

	// 4. Key state change (capacity + ACOnline) fires immediately even 1s later, without udev churn.
	s4 := s3
	s4.Capacity = 51
	s4.ACOnline = false
	udevOps, evOps = hub.diffAndCommitLocked(normalizeSnapshot(s4), true, t0.Add(31*time.Second))
	if len(udevOps) != 0 {
		t.Fatalf("capacity/online change unexpectedly touched udev: %+v", udevOps)
	}
	if len(evOps) != 2 || evOps[0].node.name != "AC" || evOps[1].node.name != "BAT0" {
		t.Fatalf("expected immediate AC + BAT0 change uevents, got %+v", evOps)
	}

	// 5. Adding and removing a peripheral triggers udev sync + add/remove uevents.
	s5 := s4
	s5.Peripherals = []PeripheralBattery{{DeviceID: 3, Name: "Mouse", Kind: "mouse", Status: "Discharging", HasCapacity: true, Capacity: 40}}
	udevOps, evOps = hub.diffAndCommitLocked(normalizeSnapshot(s5), true, t0.Add(32*time.Second))
	if len(udevOps) != 1 || udevOps[0].remove || udevOps[0].name != "hid-bat-3" {
		t.Fatalf("expected udev add for hid-bat-3, got %+v", udevOps)
	}
	if len(evOps) != 1 || evOps[0].action != "add" || evOps[0].node.name != "hid-bat-3" {
		t.Fatalf("expected add uevent for hid-bat-3, got %+v", evOps)
	}
	udevOps, evOps = hub.diffAndCommitLocked(normalizeSnapshot(s4), true, t0.Add(33*time.Second))
	if len(udevOps) != 1 || !udevOps[0].remove || udevOps[0].name != "hid-bat-3" {
		t.Fatalf("expected udev remove for hid-bat-3, got %+v", udevOps)
	}
	if len(evOps) != 1 || evOps[0].action != "remove" || evOps[0].node.name != "hid-bat-3" {
		t.Fatalf("expected remove uevent for hid-bat-3, got %+v", evOps)
	}
}
