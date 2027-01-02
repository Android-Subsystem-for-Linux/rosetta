//go:build linux || android

package boot

import (
	"bytes"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/dbusmock"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/powersupply"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/vtpm"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/decorfs"
	"github.com/godbus/dbus/v5"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func samplePowerSnapshot() powersupply.Snapshot {
	return powersupply.Snapshot{
		HasSystemSupply: true, HasBattery: true, ACOnline: true,
		Status: "Charging", HasCapacity: true, Capacity: 80,
		Health: "Good", Technology: "Li-ion",
		HasVoltage: true, VoltageUv: 4150000,
		HasCurrentNow: true, CurrentNowUa: -120000,
		HasTemp: true, TempDeciC: -50,
		HasTimeToFull: true, TimeToFullSec: 1200,
		Peripherals: []powersupply.PeripheralBattery{{
			DeviceID: 7, Name: "DualSense Controller",
			VendorID: 0x054c, ProductID: 0x0ce6, Kind: "gamepad",
			Status: "Discharging", HasCapacity: true, Capacity: 50,
		}},
	}
}

func stagePowerRuntime(t *testing.T, name string, annotations map[string]string, mounts []specs.Mount, opts RuntimeOptions) (*Runtime, context.Context, vfs.VirtualDentry, *kernel.Task) {
	t.Helper()
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version: "1.0.2", Root: &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: annotations, Mounts: mounts,
	}
	r, err := NewWithOptions(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), Sources{
		Root: []decorfs.MountOptions{{Source: rootfs}},
	}, opts)
	if err != nil {
		t.Fatalf("NewWithOptions: %v", err)
	}
	t.Cleanup(r.Close)
	if err := r.Stage(name, bootProbeStdio(t)); err != nil {
		t.Fatalf("Stage: %v", err)
	}
	ctx := r.Kernel.SupervisorContext()
	root := r.rootMount.Root(ctx)
	t.Cleanup(func() { root.DecRef(ctx) })
	return r, ctx, root, newVirtgpuTestTask(t, r, ctx, root)
}

func openUeventSocket(t *testing.T, task *kernel.Task, group uint32) *vfs.FileDescription {
	t.Helper()
	fd, serr := socket.New(task, linux.AF_NETLINK, linux.SOCK_DGRAM, linux.NETLINK_KOBJECT_UEVENT)
	if serr != nil {
		t.Fatalf("socket.New(NETLINK_KOBJECT_UEVENT): %v", serr)
	}
	t.Cleanup(func() { fd.DecRef(task) })
	var sa [12]byte
	binary.LittleEndian.PutUint16(sa[0:2], linux.AF_NETLINK)
	binary.LittleEndian.PutUint32(sa[8:12], 1<<(group-1))
	if serr := fd.Impl().(socket.Socket).Bind(task, sa[:]); serr != nil {
		t.Fatalf("bind uevent group %d: %v", group, serr)
	}
	return fd
}

func recvUevent(t *testing.T, task *kernel.Task, fd *vfs.FileDescription) []byte {
	t.Helper()
	buf := make([]byte, 4096)
	n, err := fd.Read(task, usermem.BytesIOSequence(buf), vfs.ReadOptions{})
	if err != nil {
		t.Fatalf("read uevent socket: %v", err)
	}
	return buf[:n]
}

func listDirEntries(t *testing.T, ctx context.Context, r *Runtime, root vfs.VirtualDentry, dirPath string) map[string]vfs.Dirent {
	t.Helper()
	fd, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse(dirPath), FollowFinalSymlink: true,
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
	if err != nil {
		t.Fatalf("open dir %s: %v", dirPath, err)
	}
	defer fd.DecRef(ctx)
	out := make(map[string]vfs.Dirent)
	if err := fd.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(d vfs.Dirent) error {
		if d.Name != "." && d.Name != ".." {
			out[d.Name] = d
		}
		return nil
	})); err != nil {
		t.Fatalf("IterDirents %s: %v", dirPath, err)
	}
	return out
}

func TestPowerSupplyEmptySnapshotAndReadOnlyRun(t *testing.T) {
	// 1. Empty snapshot keeps /sys/class/power_supply empty and does not mount /run/udev.
	rEmpty, ctxEmpty, rootEmpty, _ := stagePowerRuntime(
		t, "power-empty", nil,
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		RuntimeOptions{},
	)
	if entries := listDirEntries(t, ctxEmpty, rEmpty, rootEmpty, "/sys/class/power_supply"); len(entries) != 0 {
		t.Fatalf("expected empty /sys/class/power_supply, got %v", entries)
	}
	assertPathENOENT(t, ctxEmpty, rEmpty, rootEmpty, "/run/udev")

	// 2. Passive power_supply with `--tmpfs /run:ro` boots cleanly without /run/udev.
	roRun := []specs.Mount{
		{Destination: "/dev", Type: "tmpfs"},
		{Destination: "/run", Type: "tmpfs", Options: []string{"ro"}},
	}
	rRO, ctxRO, rootRO, _ := stagePowerRuntime(
		t, "power-ro-run", nil, roRun,
		RuntimeOptions{InitialPowerSupply: samplePowerSnapshot()},
	)
	assertPathENOENT(t, ctxRO, rRO, rootRO, "/run/udev")
	if got, err := readGuestTextFile(ctxRO, rRO.Kernel.VFS(), rRO.RootCreds, rootRO, "/sys/class/power_supply/BAT0/capacity"); err != nil || got != "80\n" {
		t.Fatalf("ro /run BAT0/capacity = (%q, %v), want 80", got, err)
	}
	updated := samplePowerSnapshot()
	updated.Capacity = 77
	rRO.PowerSupplyHub().Update(updated)
	if got, err := readGuestTextFile(ctxRO, rRO.Kernel.VFS(), rRO.RootCreds, rootRO, "/sys/class/power_supply/BAT0/capacity"); err != nil || got != "77\n" {
		t.Fatalf("ro /run updated BAT0/capacity = (%q, %v), want 77", got, err)
	}

	// 3. Opt-in hardware device (dev.asl.usb=true) with `--tmpfs /run:ro` still fails Stage.
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version: "1.0.2", Root: &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{"dev.asl.usb": "true"}, Mounts: roRun,
	}
	rUSB, err := NewWithOptions(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), Sources{
		Root: []decorfs.MountOptions{{Source: rootfs}},
	}, RuntimeOptions{})
	if err != nil {
		t.Fatalf("NewWithOptions usb: %v", err)
	}
	defer rUSB.Close()
	if err := rUSB.Stage("usb-ro-run", bootProbeStdio(t)); err == nil {
		t.Fatal("expected Stage to fail for dev.asl.usb=true with read-only /run")
	}
}

func assertUeventPair(t *testing.T, task *kernel.Task, sockKernel, sockUdev *vfs.FileDescription, wantAction, wantDev string) {
	t.Helper()
	kMsg := string(recvUevent(t, task, sockKernel))
	if !strings.Contains(kMsg, "ACTION="+wantAction+"\x00") ||
		!strings.Contains(kMsg, "SUBSYSTEM=power_supply\x00") ||
		!strings.Contains(kMsg, "DEVTYPE=power_supply\x00") ||
		!strings.Contains(kMsg, "DEVPATH=/devices/virtual/power_supply/"+wantDev+"\x00") {
		t.Fatalf("group 1 uevent mismatch for %s %s: %q", wantAction, wantDev, kMsg)
	}
	uMsg := recvUevent(t, task, sockUdev)
	if len(uMsg) <= 40 || string(uMsg[:8]) != "libudev\x00" || binary.BigEndian.Uint32(uMsg[8:12]) != 0xfeedcafe {
		t.Fatalf("bad group 2 libudev header len=%d", len(uMsg))
	}
	if !strings.Contains(string(uMsg[40:]), "ACTION="+wantAction+"\x00") || !strings.Contains(string(uMsg[40:]), "DEVTYPE=power_supply\x00") {
		t.Fatalf("group 2 uevent mismatch for %s %s: %q", wantAction, wantDev, string(uMsg[40:]))
	}
}

func TestPowerSupplySysfsUdevNetlinkAndSubcontainer(t *testing.T) {
	r, ctx, root, task := stagePowerRuntime(
		t, "power-full",
		map[string]string{mountspec.MultiContainerAnnotation: "true"},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		RuntimeOptions{InitialPowerSupply: samplePowerSnapshot()},
	)
	vfsObj := r.Kernel.VFS()

	if target, err := vfsObj.ReadlinkAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/sys/class/power_supply/BAT0"),
	}); err != nil || target != "../../devices/virtual/power_supply/BAT0" {
		t.Fatalf("class symlink target = (%q, %v)", target, err)
	}
	if target, err := vfsObj.ReadlinkAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/sys/devices/virtual/power_supply/hid-bat-7/subsystem"),
	}); err != nil || target != "../../../../class/power_supply" {
		t.Fatalf("subsystem symlink target = (%q, %v)", target, err)
	}
	ueventText, err := readGuestAllString(ctx, vfsObj, r.RootCreds, root, "/sys/class/power_supply/BAT0/uevent")
	if err != nil || !strings.Contains(ueventText, "DEVTYPE=power_supply\n") || !strings.Contains(ueventText, "POWER_SUPPLY_CURRENT_NOW=-120000\n") {
		t.Fatalf("BAT0/uevent = (%q, %v)", ueventText, err)
	}
	udevPad, err := readGuestAllString(ctx, vfsObj, r.RootCreds, root, "/run/udev/data/+power_supply:hid-bat-7")
	if err != nil || !strings.Contains(udevPad, "I:1000000\n") || !strings.Contains(udevPad, "E:ID_INPUT_JOYSTICK=1\n") {
		t.Fatalf("udev hid-bat-7 = (%q, %v)", udevPad, err)
	}

	sockKernel := openUeventSocket(t, task, 1)
	sockUdev := openUeventSocket(t, task, 2)
	next := samplePowerSnapshot()
	next.ACOnline, next.Status, next.Capacity = false, "Discharging", 79
	next.Peripherals = []powersupply.PeripheralBattery{{
		DeviceID: 9, Name: "Stylus Pen", Kind: "stylus", Status: "Full", HasCapacity: true, Capacity: 100,
	}}
	r.PowerSupplyHub().Update(next)

	assertUeventPair(t, task, sockKernel, sockUdev, "remove", "hid-bat-7")
	assertUeventPair(t, task, sockKernel, sockUdev, "change", "AC")
	assertUeventPair(t, task, sockKernel, sockUdev, "change", "BAT0")
	assertUeventPair(t, task, sockKernel, sockUdev, "add", "hid-bat-9")
	assertPathENOENT(t, ctx, r, root, "/run/udev/data/+power_supply:hid-bat-7")
	if got, err := readGuestAllString(ctx, vfsObj, r.RootCreds, root, "/run/udev/data/+power_supply:hid-bat-9"); err != nil || !strings.Contains(got, "E:ID_INPUT_TABLET=1\n") {
		t.Fatalf("root udev hid-bat-9 = (%q, %v)", got, err)
	}

	r.mu.Lock()
	r.started = true
	r.mu.Unlock()
	defer func() { r.mu.Lock(); r.started = false; r.mu.Unlock() }()
	subSpec := multiContainerSpec(t.TempDir(), "sub-power")
	subSrc, err := SourcesForSpec(subSpec, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-power", subSpec, subSrc, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer: %v", err)
	}
	subRoot := r.subs["sub-power"].rootMount.Root(ctx)
	defer subRoot.DecRef(ctx)
	if _, err := readGuestAllString(ctx, vfsObj, r.RootCreds, subRoot, "/run/udev/data/+power_supply:hid-bat-9"); err != nil {
		t.Fatalf("subcontainer missing hid-bat-9 udev: %v", err)
	}
	next.Peripherals = nil
	r.PowerSupplyHub().Update(next)
	assertPathENOENT(t, ctx, r, subRoot, "/run/udev/data/+power_supply:hid-bat-9")
	if err := r.DestroySubcontainer("sub-power"); err != nil {
		t.Fatalf("DestroySubcontainer: %v", err)
	}
}

func checkpointPowerContainer(t *testing.T, dataDir, rootfs, name string, annotations map[string]string, initial powersupply.Snapshot, beforeSave func(*testing.T, *Runtime) func()) (string, *specs.Spec, Sources) {
	t.Helper()
	spec := multiContainerSpec(rootfs, name)
	spec.Process.Args = []string{mountspec.MountPath + "/" + mountspec.InitResourcePath}
	for k, v := range annotations {
		spec.Annotations[k] = v
	}
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := NewWithOptions(checkpointProbePlatform{}, spec, 1, nil, testCoreResources(t), dataDir, sources, RuntimeOptions{InitialPowerSupply: initial})
	if err != nil {
		t.Fatal(err)
	}
	if err := r.Stage(name, bootProbeStdio(t)); err != nil {
		r.Close()
		t.Fatal(err)
	}
	var stopHook func()
	if beforeSave != nil {
		stopHook = beforeSave(t, r)
	}
	createCheckpointTestInitProcess(t, r)
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()
	ckptPath := saveCheckpointToFile(t, r)
	if stopHook != nil {
		stopHook()
	}
	r.mu.Lock()
	r.started = false
	r.mu.Unlock()
	r.Close()
	return ckptPath, spec, sources
}

func installSavedReadFD(t *testing.T, r *Runtime, fdNum int32, guestPath string, flags uint32, preRead bool) {
	t.Helper()
	ctx := r.Kernel.SupervisorContext()
	root := r.rootMount.Root(ctx)
	defer root.DecRef(ctx)
	fd, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse(guestPath), FollowFinalSymlink: true,
	}, &vfs.OpenOptions{Flags: flags})
	if err != nil {
		t.Fatalf("open %s: %v", guestPath, err)
	}
	if preRead {
		var buf [64]byte
		if _, err := fd.Read(ctx, usermem.BytesIOSequence(buf[:]), vfs.ReadOptions{}); err != nil && err != io.EOF {
			fd.DecRef(ctx)
			t.Fatalf("pre-read %s: %v", guestPath, err)
		}
	}
	if _, err := r.fdTable.NewFDAt(ctx, fdNum, fd, kernel.FDFlags{}); err != nil {
		fd.DecRef(ctx)
		t.Fatalf("NewFDAt(%d): %v", fdNum, err)
	}
	fd.DecRef(ctx)
}

func assertDirInoMatchesStat(t *testing.T, ctx context.Context, r *Runtime, root vfs.VirtualDentry, dirPath string) {
	t.Helper()
	entries := listDirEntries(t, ctx, r, root, dirPath)
	for name, d := range entries {
		st, err := r.Kernel.VFS().StatAt(ctx, r.RootCreds, &vfs.PathOperation{
			Root: root, Start: root, Path: fspath.Parse(dirPath + "/" + name),
		}, &vfs.StatOptions{Mask: linux.STATX_INO})
		if err != nil {
			t.Fatalf("stat %s/%s: %v", dirPath, name, err)
		}
		if d.Ino != st.Ino {
			t.Fatalf("%s/%s d_ino=%d != st_ino=%d", dirPath, name, d.Ino, st.Ino)
		}
	}
}

func restorePowerImage(t *testing.T, ckptPath, dataDir string, spec *specs.Spec, sources Sources, snap powersupply.Snapshot) *Runtime {
	t.Helper()
	img, err := OpenImage(ckptPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = img.Close() }()
	mem, err := newMemoryFile()
	if err != nil {
		t.Fatal(err)
	}
	restored, err := RestoreWithOptions(checkpointProbePlatform{}, spec, mem, testCoreResources(t), dataDir, sources, img, bootProbeStdio(t), RuntimeOptions{
		InitialPowerSupply: snap,
	})
	if err != nil {
		t.Fatalf("RestoreWithOptions: %v", err)
	}
	t.Cleanup(restored.Close)
	return restored
}

func assertDeadDynamicFD(t *testing.T, ctx context.Context, fd *vfs.FileDescription, label string) {
	t.Helper()
	_, err := fd.Seek(ctx, 0, linux.SEEK_SET)
	if err == nil {
		var buf [64]byte
		_, err = fd.Read(ctx, usermem.BytesIOSequence(buf[:]), vfs.ReadOptions{})
	}
	if !errors.Is(err, linuxerr.ENODEV) {
		t.Fatalf("%s err = %v, want ENODEV", label, err)
	}
}

func assertRestoredPowerFDsAndReattach(t *testing.T, restored *Runtime, rCtx context.Context, rRoot vfs.VirtualDentry, fdBatCap, fdHidCap, fdHidDir int32, snap powersupply.Snapshot) {
	t.Helper()
	fdt := restored.initTG.Leader().FDTable()
	batFD, _ := fdt.Get(fdBatCap)
	if batFD == nil {
		t.Fatal("missing restored BAT0/capacity FD")
	}
	defer batFD.DecRef(rCtx)
	if _, err := batFD.Seek(rCtx, 0, linux.SEEK_SET); err != nil {
		t.Fatalf("seek BAT0/capacity: %v", err)
	}
	if got, err := readRemainingVFS(rCtx, batFD); err != nil || got != "62\n" {
		t.Fatalf("restored BAT0/capacity FD = (%q, %v), want 62", got, err)
	}

	hidFD, _ := fdt.Get(fdHidCap)
	if hidFD == nil {
		t.Fatal("missing restored hid-bat-7/capacity FD")
	}
	defer hidFD.DecRef(rCtx)
	assertDeadDynamicFD(t, rCtx, hidFD, "removed hid-bat-7/capacity FD")

	hidDirFD, _ := fdt.Get(fdHidDir)
	if hidDirFD == nil {
		t.Fatal("missing restored hid-bat-7 dir FD")
	}
	defer hidDirFD.DecRef(rCtx)

	// Re-attaching same hid-bat-7 must NOT resurrect dead file/dir FDs, and broadcasts uevent.
	sockUdev := openUeventSocket(t, restored.initTG.Leader(), 2)
	snap.Peripherals = append(snap.Peripherals, powersupply.PeripheralBattery{
		DeviceID: 7, Name: "Reconnected Pad", Kind: "gamepad", Status: "Charging", HasCapacity: true, Capacity: 95,
	})
	restored.PowerSupplyHub().Update(snap)
	uMsg := recvUevent(t, restored.initTG.Leader(), sockUdev)
	if !strings.Contains(string(uMsg[40:]), "ACTION=add\x00") || !strings.Contains(string(uMsg[40:]), "hid-bat-7\x00") {
		t.Fatalf("expected post-restore add uevent for hid-bat-7, got %q", string(uMsg[40:]))
	}
	assertDeadDynamicFD(t, rCtx, hidFD, "old hid-bat-7/capacity FD after re-attach")
	var liveChildren int
	if err := hidDirFD.IterDirents(rCtx, vfs.IterDirentsCallbackFunc(func(d vfs.Dirent) error {
		if d.Name != "." && d.Name != ".." {
			liveChildren++
		}
		return nil
	})); err != nil || liveChildren != 0 {
		t.Fatalf("dead hid-bat-7 dir FD resurrected entries=%d err=%v", liveChildren, err)
	}
	if got, err := readGuestTextFile(rCtx, restored.Kernel.VFS(), restored.RootCreds, rRoot, "/sys/class/power_supply/hid-bat-7/capacity"); err != nil || got != "95\n" {
		t.Fatalf("new hid-bat-7/capacity = (%q, %v), want 95", got, err)
	}
}

func TestPowerSupplyCheckpointRestoreRoundTrip(t *testing.T) {
	const (
		fdBatCap int32 = 40
		fdHidCap int32 = 41
		fdHidDir int32 = 42
	)
	dataDir, rootfs := t.TempDir(), t.TempDir()
	ckptPath, spec, sources := checkpointPowerContainer(t, dataDir, rootfs, "ckpt-power", nil, samplePowerSnapshot(), func(t *testing.T, r *Runtime) func() {
		installSavedReadFD(t, r, fdBatCap, "/sys/class/power_supply/BAT0/capacity", linux.O_RDONLY, true)
		installSavedReadFD(t, r, fdHidCap, "/sys/devices/virtual/power_supply/hid-bat-7/capacity", linux.O_RDONLY, true)
		installSavedReadFD(t, r, fdHidDir, "/sys/devices/virtual/power_supply/hid-bat-7", linux.O_RDONLY|linux.O_DIRECTORY, false)
		var stop atomic.Bool
		done := make(chan struct{})
		go func() {
			defer close(done)
			snap := samplePowerSnapshot()
			for i := int64(0); !stop.Load(); i++ {
				snap.TempDeciC = 250 + (i % 50)
				r.PowerSupplyHub().Update(snap)
			}
		}()
		return func() {
			stop.Store(true)
			<-done
		}
	})

	restoredSnap := powersupply.Snapshot{
		HasSystemSupply: true, HasBattery: true, ACOnline: false, Status: "Discharging",
		HasCapacity: true, Capacity: 62, Health: "Good", Technology: "Li-ion",
		Peripherals: []powersupply.PeripheralBattery{{
			DeviceID: 9, Name: "New Mouse", Kind: "mouse", Status: "Discharging", HasCapacity: true, Capacity: 88,
		}},
	}
	restored := restorePowerImage(t, ckptPath, dataDir, spec, sources, restoredSnap)
	rCtx := restored.Kernel.SupervisorContext()
	rRoot := restored.rootMount.Root(rCtx)
	defer rRoot.DecRef(rCtx)

	assertDirInoMatchesStat(t, rCtx, restored, rRoot, "/sys/devices/virtual/power_supply")
	assertDirInoMatchesStat(t, rCtx, restored, rRoot, "/sys/devices/virtual/power_supply/BAT0")
	assertPathENOENT(t, rCtx, restored, rRoot, "/run/udev/data/+power_supply:hid-bat-7")
	assertPathENOENT(t, rCtx, restored, rRoot, "/sys/devices/virtual/power_supply/hid-bat-7")
	if _, err := readGuestAllString(rCtx, restored.Kernel.VFS(), restored.RootCreds, rRoot, "/run/udev/data/+power_supply:hid-bat-9"); err != nil {
		t.Fatalf("restored missing hid-bat-9 udev: %v", err)
	}
	assertRestoredPowerFDsAndReattach(t, restored, rCtx, rRoot, fdBatCap, fdHidCap, fdHidDir, restoredSnap)
}

func TestPowerSupplyVTPMAndNoUdevRestore(t *testing.T) {
	t.Run("vTPM_udev_preserved", func(t *testing.T) {
		sockPath := filepath.Join(dbusmock.ShortTempDir(t), "tpm")
		dbusmock.Start(t, sockPath, func(_ *dbusmock.Conn, _, member string, _ []any) ([]any, *dbus.Error) {
			switch member {
			case "Snapshot":
				return []any{[]byte("vtpm-state")}, nil
			case "Restore":
				return nil, nil
			default:
				return nil, dbusmock.ErrnoError(unix.ENOSYS, member)
			}
		})
		dataDir, rootfs := t.TempDir(), t.TempDir()
		ckptPath, spec, sources := checkpointPowerContainer(t, dataDir, rootfs, "ckpt-vtpm-power",
			map[string]string{mountspec.TpmSocketAnnotation: sockPath}, samplePowerSnapshot(), nil)
		next := samplePowerSnapshot()
		next.Peripherals = nil
		restored := restorePowerImage(t, ckptPath, dataDir, spec, sources, next)
		rCtx := restored.Kernel.SupervisorContext()
		rRoot := restored.rootMount.Root(rCtx)
		defer rRoot.DecRef(rCtx)
		tpmUdev := fmt.Sprintf("/run/udev/data/c%d:%d", vtpm.RawMajor, vtpm.RawMinor)
		if _, err := readGuestTextFile(rCtx, restored.Kernel.VFS(), restored.RootCreds, rRoot, tpmUdev); err != nil {
			t.Fatalf("vTPM udev %s lost during power reconcile: %v", tpmUdev, err)
		}
		assertPathENOENT(t, rCtx, restored, rRoot, "/run/udev/data/+power_supply:hid-bat-7")
	})

	t.Run("no_udev_image_restores_cleanly", func(t *testing.T) {
		dataDir, rootfs := t.TempDir(), t.TempDir()
		ckptPath, spec, sources := checkpointPowerContainer(t, dataDir, rootfs, "ckpt-no-udev", nil, powersupply.Snapshot{}, nil)
		restored := restorePowerImage(t, ckptPath, dataDir, spec, sources, samplePowerSnapshot())
		rCtx := restored.Kernel.SupervisorContext()
		rRoot := restored.rootMount.Root(rCtx)
		defer rRoot.DecRef(rCtx)
		assertPathENOENT(t, rCtx, restored, rRoot, "/run/udev")
		if got, err := readGuestTextFile(rCtx, restored.Kernel.VFS(), restored.RootCreds, rRoot, "/sys/class/power_supply/BAT0/capacity"); err != nil || got != "80\n" {
			t.Fatalf("restored BAT0/capacity = (%q, %v), want 80", got, err)
		}
	})
}

func TestPowerSupplyMissingRestoreCustomSysfsErrors(t *testing.T) {
	t.Run("missing_dir_provider", func(t *testing.T) {
		dataDir, rootfs := t.TempDir(), t.TempDir()
		ckptPath, spec, _ := checkpointPowerContainer(t, dataDir, rootfs, "ckpt-missing-dir", nil, samplePowerSnapshot(), nil)
		img, err := OpenImage(ckptPath)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = img.Close() }()
		mem, err := newMemoryFile()
		if err != nil {
			t.Fatal(err)
		}
		opts, err := parseKernelOptions(spec)
		if err != nil {
			t.Fatal(err)
		}
		resImgs, err := parseResourceImages(img.Metadata[metadataResourceImages])
		if err != nil {
			t.Fatal(err)
		}
		k := &kernel.Kernel{Platform: checkpointProbePlatform{}}
		k.SetMemoryFile(mem)
		var decorfsType *decorfs.FilesystemType
		var vtpmDev *vtpm.Device
		err = img.load(k, &opts.network, bootProbeStdio(t), false, dataDir, "", testCoreResources(t), resImgs, nil, &decorfsType, &vtpmDev)
		if err == nil || !strings.Contains(err.Error(), "DynamicDirProvider") {
			t.Fatalf("expected missing DynamicDirProvider error, got: %v", err)
		}
		mem.Destroy()
	})

	t.Run("missing_dynamic_file_callback", func(t *testing.T) {
		dataDir, rootfs := t.TempDir(), t.TempDir()
		ckptPath, spec, sources := checkpointPowerContainer(t, dataDir, rootfs, "ckpt-missing-file", nil, samplePowerSnapshot(), mountExtraDynamicSysfs)
		img, err := OpenImage(ckptPath)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = img.Close() }()
		mem, err := newMemoryFile()
		if err != nil {
			t.Fatal(err)
		}
		restored, err := RestoreWithOptions(checkpointProbePlatform{}, spec, mem, testCoreResources(t), dataDir, sources, img, bootProbeStdio(t), RuntimeOptions{})
		if err == nil {
			restored.Close()
		}
		if err == nil || !strings.Contains(err.Error(), "DynamicContent") {
			t.Fatalf("expected missing DynamicContent error, got: %v", err)
		}
	})
}

func mountExtraDynamicSysfs(t *testing.T, r *Runtime) func() {
	ctx := r.Kernel.SupervisorContext()
	root := r.rootMount.Root(ctx)
	defer root.DecRef(ctx)
	if err := r.ensureMountTarget(r.rootMount, "/extra-sys"); err != nil {
		t.Fatal(err)
	}
	custom := &sys.CustomSysfs{
		Devices: map[string]*sys.CustomDir{
			"virtual": {Dirs: map[string]*sys.CustomDir{
				"probe": {Dynamic: map[string]sys.DynamicContent{
					"val": func(_ context.Context, buf *bytes.Buffer) error {
						buf.WriteString("ok\n")
						return nil
					},
				}},
			}},
		},
	}
	if _, err := r.Kernel.VFS().MountAt(ctx, r.RootCreds, "", &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/extra-sys"),
	}, sys.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true, InternalData: &sys.InternalData{Custom: custom}},
	}); err != nil {
		t.Fatalf("mount /extra-sys: %v", err)
	}
	return nil
}

type raceDynamicDirProvider struct {
	mu          sync.Mutex
	entries     map[string]uint64
	inList      chan struct{}
	releaseList chan struct{}
	listHooked  bool
}

func (p *raceDynamicDirProvider) List(_ context.Context) []sys.DynamicEntry {
	p.mu.Lock()
	var out []sys.DynamicEntry
	for name, gen := range p.entries {
		out = append(out, sys.DynamicEntry{
			Name: name, Kind: sys.DynamicEntryFile, Gen: gen, Mode: 0o444,
			Content: func(_ context.Context, buf *bytes.Buffer) error { return nil },
		})
	}
	hook := p.listHooked
	p.listHooked = false
	p.mu.Unlock()
	if hook {
		close(p.inList)
		<-p.releaseList
	}
	return out
}

func (p *raceDynamicDirProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	gen, ok := p.entries[name]
	if !ok {
		return sys.DynamicEntry{}, false
	}
	return sys.DynamicEntry{
		Name: name, Kind: sys.DynamicEntryFile, Gen: gen, Mode: 0o444,
		Content: func(_ context.Context, buf *bytes.Buffer) error { return nil },
	}, true
}

func (p *raceDynamicDirProvider) EntryValid(name string, gen uint64) bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	cur, ok := p.entries[name]
	return ok && cur == gen
}

func TestDynamicSysfsIterDirentsConcurrentLookupAndLiveResume(t *testing.T) {
	t.Run("iter_dirents_preserves_concurrent_lookup_ino", func(t *testing.T) {
		r, ctx, root, _ := stagePowerRuntime(t, "sysfs-race", nil, nil, RuntimeOptions{})
		if err := r.ensureMountTarget(r.rootMount, "/race-sys"); err != nil {
			t.Fatal(err)
		}
		prov := &raceDynamicDirProvider{
			entries:     map[string]uint64{"old": 1},
			inList:      make(chan struct{}),
			releaseList: make(chan struct{}),
			listHooked:  true,
		}
		custom := &sys.CustomSysfs{
			Devices: map[string]*sys.CustomDir{
				"virtual": {Dirs: map[string]*sys.CustomDir{
					"dyn": {DynamicProvider: prov},
				}},
			},
		}
		if _, err := r.Kernel.VFS().MountAt(ctx, r.RootCreds, "", &vfs.PathOperation{
			Root: root, Start: root, Path: fspath.Parse("/race-sys"),
		}, sys.Name, &vfs.MountOptions{
			GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true, InternalData: &sys.InternalData{Custom: custom}},
		}); err != nil {
			t.Fatalf("mount /race-sys: %v", err)
		}

		var iterErr error
		iterDone := make(chan struct{})
		go func() {
			defer close(iterDone)
			fd, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, &vfs.PathOperation{
				Root: root, Start: root, Path: fspath.Parse("/race-sys/devices/virtual/dyn"),
			}, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
			if err != nil {
				iterErr = err
				return
			}
			defer fd.DecRef(ctx)
			iterErr = fd.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(vfs.Dirent) error { return nil }))
		}()

		// Wait until List() has snapshotted {"old"}, then add & lookup "new" before IterDirents commits.
		<-prov.inList
		prov.mu.Lock()
		prov.entries["new"] = 1
		prov.mu.Unlock()
		stBefore, err := r.Kernel.VFS().StatAt(ctx, r.RootCreds, &vfs.PathOperation{
			Root: root, Start: root, Path: fspath.Parse("/race-sys/devices/virtual/dyn/new"),
		}, &vfs.StatOptions{Mask: linux.STATX_INO})
		if err != nil {
			close(prov.releaseList)
			t.Fatalf("StatAt(new) before IterDirents commit: %v", err)
		}
		close(prov.releaseList)
		<-iterDone
		if iterErr != nil {
			t.Fatalf("IterDirents: %v", iterErr)
		}

		// Second IterDirents must report the exact same inode allocated by concurrent Lookup.
		got := listDirEntries(t, ctx, r, root, "/race-sys/devices/virtual/dyn")
		d, ok := got["new"]
		if !ok {
			t.Fatalf("missing 'new' in second IterDirents: %v", got)
		}
		if d.Ino != stBefore.Ino {
			t.Fatalf("concurrent Lookup ino clobbered by IterDirents: got %d, want %d", d.Ino, stBefore.Ino)
		}
	})

	t.Run("leave_running_checkpoint_does_not_mutate_parentDir", func(t *testing.T) {
		const fdTTF int32 = 45
		dataDir, rootfs := t.TempDir(), t.TempDir()
		spec := &specs.Spec{
			Version: "1.0.2", Root: &specs.Root{Path: rootfs},
			Process: &specs.Process{Args: []string{"/mnt/asl/opt/init/tini"}, Cwd: "/"},
			Mounts:  []specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		}
		sources := Sources{Root: []decorfs.MountOptions{{Source: rootfs}}}
		r, err := NewWithOptions(checkpointProbePlatform{}, spec, 1, nil, testCoreResources(t), dataDir, sources, RuntimeOptions{
			InitialPowerSupply: samplePowerSnapshot(),
		})
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if err := r.Stage("ckpt-live-resume", bootProbeStdio(t)); err != nil {
			t.Fatal(err)
		}
		installSavedReadFD(t, r, fdTTF, "/sys/class/power_supply/BAT0/time_to_full_now", linux.O_RDONLY, true)
		createCheckpointTestInitProcess(t, r)
		r.mu.Lock()
		r.started = true
		r.mu.Unlock()
		defer func() {
			r.mu.Lock()
			r.started = false
			r.mu.Unlock()
		}()

		// Checkpoint 1 while time_to_full_now is temporarily absent: saveParentDir
		// writes nil to the stream without mutating live parentDir.
		noTTF := samplePowerSnapshot()
		noTTF.HasTimeToFull = false
		r.PowerSupplyHub().Update(noTTF)
		_ = saveCheckpointToFile(t, r)

		// Entry becomes valid again on the still-running container; Checkpoint 2
		// must still save its live parentDir and rebind cleanly on restore.
		withTTF := samplePowerSnapshot()
		withTTF.TimeToFullSec = 2400
		r.PowerSupplyHub().Update(withTTF)
		ckpt2 := saveCheckpointToFile(t, r)

		restoredSnap := samplePowerSnapshot()
		restoredSnap.TimeToFullSec = 3600
		restored := restorePowerImage(t, ckpt2, dataDir, spec, sources, restoredSnap)
		rCtx := restored.Kernel.SupervisorContext()
		fd, _ := restored.initTG.Leader().FDTable().Get(fdTTF)
		if fd == nil {
			t.Fatal("missing restored BAT0/time_to_full_now FD")
		}
		defer fd.DecRef(rCtx)
		if _, err := fd.Seek(rCtx, 0, linux.SEEK_SET); err != nil {
			t.Fatalf("seek restored time_to_full_now: %v", err)
		}
		if got, err := readRemainingVFS(rCtx, fd); err != nil || got != "3600\n" {
			t.Fatalf("restored time_to_full_now FD after prior leaveRunning ckpt = (%q, %v), want 3600", got, err)
		}
	})
}
