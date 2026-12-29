//go:build linux || android

package vinput

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const inputPropButtonpad = 0x02

func openTestClient(d *evdevDevice) *evdevFD {
	fd := &evdevFD{dev: d, clockID: linux.CLOCK_MONOTONIC}
	d.mu.Lock()
	d.clients[fd] = struct{}{}
	d.mu.Unlock()
	return fd
}

func runIoctl(t *testing.T, fd *evdevFD, cmd uint32, size int) []byte {
	t.Helper()
	mem := &usermem.BytesIO{Bytes: make([]byte, size+16)}
	var args arch.SyscallArguments
	args[1].Value = uintptr(cmd)
	args[2].Value = uintptr(hostarch.Addr(0))
	if _, err := fd.Ioctl(context.Background(), mem, 0, args); err != nil {
		t.Fatalf("ioctl(%#x): %v", cmd, err)
	}
	return mem.Bytes[:size]
}

func readAbsInfo(t *testing.T, fd *evdevFD, code uint16) absInfo {
	t.Helper()
	raw := runIoctl(t, fd, linux.IOR(evIocType, evNRAbsBase+uint32(code), sizeAbsInfo), sizeAbsInfo)
	return absInfo{
		value:      int32(binary.LittleEndian.Uint32(raw[0:4])),
		minimum:    int32(binary.LittleEndian.Uint32(raw[4:8])),
		maximum:    int32(binary.LittleEndian.Uint32(raw[8:12])),
		fuzz:       int32(binary.LittleEndian.Uint32(raw[12:16])),
		flat:       int32(binary.LittleEndian.Uint32(raw[16:20])),
		resolution: int32(binary.LittleEndian.Uint32(raw[20:24])),
	}
}

func hasBit(bits []byte, bit int) bool {
	return bit >= 0 && bit/8 < len(bits) && bits[bit/8]&(1<<(uint(bit)%8)) != 0
}

func readAllEvents(t *testing.T, fd *evdevFD, count int) []rawInputEvent {
	t.Helper()
	out := make([]rawInputEvent, 0, count)
	deadline := time.Now().Add(2 * time.Second)
	buf := make([]byte, min(count, 512)*sizeInputEvent)
	for len(out) < count {
		if fd.Readiness(waiter.ReadableEvents) == 0 {
			if time.Now().After(deadline) {
				t.Fatalf("timed out reading events: got %d, want %d", len(out), count)
			}
			time.Sleep(time.Millisecond)
			continue
		}
		wantBytes := min(len(buf), (count-len(out))*sizeInputEvent)
		n, err := fd.Read(context.Background(), usermem.BytesIOSequence(buf[:wantBytes]), vfs.ReadOptions{})
		if err != nil {
			t.Fatalf("evdevFD.Read: %v", err)
		}
		for off := 0; off+sizeInputEvent <= int(n); off += sizeInputEvent {
			out = append(out, rawInputEvent{
				sec:   int64(binary.LittleEndian.Uint64(buf[off : off+8])),
				usec:  int64(binary.LittleEndian.Uint64(buf[off+8 : off+16])),
				etype: binary.LittleEndian.Uint16(buf[off+16 : off+18]),
				code:  binary.LittleEndian.Uint16(buf[off+18 : off+20]),
				value: int32(binary.LittleEndian.Uint32(buf[off+20 : off+24])),
			})
		}
	}
	return out
}

func shortSocketPath(t *testing.T, name string) string {
	t.Helper()
	dir := t.TempDir()
	p := filepath.Join(dir, name)
	if len(p) < 100 {
		return p
	}
	shortDir, err := os.MkdirTemp("/tmp", "vi-*")
	if err != nil {
		t.Fatalf("MkdirTemp: %v", err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(shortDir) })
	return filepath.Join(shortDir, name)
}

func encodeInputEvent(dst []byte, etype, code uint16, value int32) {
	binary.LittleEndian.PutUint64(dst[inputEvtOffSec:inputEvtOffSec+8], 0)
	binary.LittleEndian.PutUint64(dst[inputEvtOffUsec:inputEvtOffUsec+8], 0)
	binary.LittleEndian.PutUint16(dst[inputEvtOffType:inputEvtOffType+2], etype)
	binary.LittleEndian.PutUint16(dst[inputEvtOffCode:inputEvtOffCode+2], code)
	binary.LittleEndian.PutUint32(dst[inputEvtOffValue:inputEvtOffValue+4], uint32(value))
}

func buildGeometryPacket(targetDev uint8, widthMM, heightMM uint32) []byte {
	pkt := make([]byte, inputGeometryPacketBytes)
	pkt[0] = PacketDevGeometry
	pkt[inputGeomOffTargetDevIdx] = targetDev
	binary.LittleEndian.PutUint32(pkt[inputGeomOffWidthMM:inputGeomOffWidthMM+4], widthMM)
	binary.LittleEndian.PutUint32(pkt[inputGeomOffHeightMM:inputGeomOffHeightMM+4], heightMM)
	return pkt
}

func verifyTabletCapabilities(t *testing.T, fd *evdevFD, wantName, wantPhys string, wantProduct uint16, wantProp, forbidProp int) {
	t.Helper()
	idRaw := runIoctl(t, fd, linux.IOR(evIocType, evNRID, 8), 8)
	if got := binary.LittleEndian.Uint16(idRaw[4:6]); got != wantProduct {
		t.Fatalf("product = %#04x, want %#04x", got, wantProduct)
	}
	nameRaw := runIoctl(t, fd, linux.IOR(evIocType, evNRName, 64), 64)
	if !bytes.HasPrefix(nameRaw, append([]byte(wantName), 0)) {
		t.Fatalf("name = %q, want %q", bytes.TrimRight(nameRaw, "\x00"), wantName)
	}
	physRaw := runIoctl(t, fd, linux.IOR(evIocType, evNRPhys, 64), 64)
	if !bytes.HasPrefix(physRaw, append([]byte(wantPhys), 0)) {
		t.Fatalf("phys = %q, want %q", bytes.TrimRight(physRaw, "\x00"), wantPhys)
	}
	propBits := runIoctl(t, fd, linux.IOR(evIocType, evNRProp, 4), 4)
	if !hasBit(propBits, wantProp) || hasBit(propBits, forbidProp) {
		t.Fatalf("propBits = %x, want bit %d set and bit %d clear", propBits, wantProp, forbidProp)
	}
	evBits := runIoctl(t, fd, linux.IOR(evIocType, evNRBitBase, 4), 4)
	for _, bit := range []int{evSyn, evKey, evAbs} {
		if !hasBit(evBits, bit) {
			t.Fatalf("evBits missing %d", bit)
		}
	}
	if hasBit(evBits, evRel) {
		t.Fatalf("tablet device unexpectedly advertises EV_REL")
	}
	keyBits := runIoctl(t, fd, linux.IOR(evIocType, evNRBitBase+evKey, (keyMax+8)/8), (keyMax+8)/8)
	for _, bit := range []int{btnToolPen, btnToolRubber, btnTouch, btnStylus, btnStylus2} {
		if !hasBit(keyBits, bit) {
			t.Fatalf("keyBits missing %#x", bit)
		}
	}
	absBits := runIoctl(t, fd, linux.IOR(evIocType, evNRBitBase+evAbs, (absMax+8)/8), (absMax+8)/8)
	for _, bit := range []int{absX, absY, absPressure, absDistance, absTiltX, absTiltY} {
		if !hasBit(absBits, bit) {
			t.Fatalf("absBits missing %#x", bit)
		}
	}
	for _, mtBit := range []int{absMTSlot, absMTPositionX, absMTPositionY, absMTTrackingID} {
		if hasBit(absBits, mtBit) {
			t.Fatalf("tablet device unexpectedly advertises MT axis %#x", mtBit)
		}
	}
}

func verifyTabletAbsAxes(t *testing.T, fd *evdevFD) {
	t.Helper()
	xInfo := readAbsInfo(t, fd, absX)
	yInfo := readAbsInfo(t, fd, absY)
	if xInfo.minimum != 0 || xInfo.maximum != absCoordMax || xInfo.resolution <= 0 {
		t.Fatalf("ABS_X = %+v, want [0..%d] with non-zero resolution", xInfo, absCoordMax)
	}
	if yInfo.minimum != 0 || yInfo.maximum != absCoordMax || yInfo.resolution <= 0 {
		t.Fatalf("ABS_Y = %+v, want [0..%d] with non-zero resolution", yInfo, absCoordMax)
	}
	pInfo := readAbsInfo(t, fd, absPressure)
	if pInfo.minimum != 0 || pInfo.maximum != inputPressureMax {
		t.Fatalf("ABS_PRESSURE = %+v, want [0..%d]", pInfo, inputPressureMax)
	}
	dInfo := readAbsInfo(t, fd, absDistance)
	if dInfo.minimum != 0 || dInfo.maximum != inputDistanceMax {
		t.Fatalf("ABS_DISTANCE = %+v, want [0..%d]", dInfo, inputDistanceMax)
	}
	for _, code := range []uint16{absTiltX, absTiltY} {
		tilt := readAbsInfo(t, fd, code)
		if tilt.minimum != -inputTiltMax || tilt.maximum != inputTiltMax || tilt.resolution != tiltResolution {
			t.Fatalf("tilt axis %#x = %+v, want [-%d..%d] res=%d", code, tilt, inputTiltMax, inputTiltMax, tiltResolution)
		}
	}
}

func TestStylusAndTabletSpecsSysfsAndUdev(t *testing.T) {
	if NumDevices != 7 {
		t.Fatalf("NumDevices = %d, want 7", NumDevices)
	}
	hub := NewHub("", nil, nil)
	cases := []struct {
		devIdx     int
		name       string
		phys       string
		product    uint16
		wantProp   int
		forbidProp int
	}{
		{DevStylus, "asl-stylus", "asl/input4", 0x0014, inputPropDirect, inputPropPointer},
		{DevGraphicsTablet, "asl-graphics-tablet", "asl/input5", 0x0015, inputPropPointer, inputPropDirect},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			fd := openTestClient(hub.devs[tc.devIdx])
			verifyTabletCapabilities(t, fd, tc.name, tc.phys, tc.product, tc.wantProp, tc.forbidProp)
			verifyTabletAbsAxes(t, fd)
		})
	}

	custom := &sys.CustomSysfs{}
	PopulateSysfs(custom)
	for i := range NumDevices {
		inName := fmt.Sprintf("input%d", i)
		evName := fmt.Sprintf("event%d", i)
		if custom.Devices["virtual"].Dirs["input"].Dirs[inName] == nil {
			t.Fatalf("missing sysfs virtual/input/%s", inName)
		}
		if custom.Class["input"].Symlinks[evName] == "" {
			t.Fatalf("missing sysfs class/input/%s", evName)
		}
		devKey := fmt.Sprintf("%d:%d", CharMajor, MinorBase+i)
		if custom.DevChar[devKey] == "" {
			t.Fatalf("missing sysfs dev/char/%s", devKey)
		}
	}
	udev := UdevEntries()
	if len(udev) != NumDevices {
		t.Fatalf("len(UdevEntries()) = %d, want %d", len(udev), NumDevices)
	}
	for _, devIdx := range []int{DevStylus, DevGraphicsTablet} {
		key := fmt.Sprintf("c%d:%d", CharMajor, MinorBase+devIdx)
		if !strings.Contains(udev[key], "E:ID_INPUT_TABLET=1\n") {
			t.Fatalf("udev[%s] = %q, missing E:ID_INPUT_TABLET=1", key, udev[key])
		}
	}
	if got := udev["c13:70"]; !strings.Contains(got, "E:ID_INPUT=1\n") || !strings.Contains(got, "E:ID_INPUT_TOUCHPAD=1\n") {
		t.Fatalf("udev[c13:70] = %q, want ID_INPUT and ID_INPUT_TOUCHPAD", got)
	}
	for k, v := range udev {
		if strings.Contains(v, "LIBINPUT_DEVICE_GROUP") {
			t.Fatalf("udev[%s] unexpectedly sets LIBINPUT_DEVICE_GROUP: %q", k, v)
		}
	}
}

func TestTouchpadSpecAndGeometryImmutability(t *testing.T) {
	hub := NewHub("", nil, nil)
	fd := openTestClient(hub.devs[DevTouchpad])

	idRaw := runIoctl(t, fd, linux.IOR(evIocType, evNRID, 8), 8)
	if got := binary.LittleEndian.Uint16(idRaw[4:6]); got != 0x0016 {
		t.Fatalf("product = %#04x, want 0x0016", got)
	}
	nameRaw := runIoctl(t, fd, linux.IOR(evIocType, evNRName, 64), 64)
	if !bytes.HasPrefix(nameRaw, []byte("asl-touchpad\x00")) {
		t.Fatalf("name = %q, want asl-touchpad", bytes.TrimRight(nameRaw, "\x00"))
	}
	physRaw := runIoctl(t, fd, linux.IOR(evIocType, evNRPhys, 64), 64)
	if !bytes.HasPrefix(physRaw, []byte("asl/input6\x00")) {
		t.Fatalf("phys = %q, want asl/input6", bytes.TrimRight(physRaw, "\x00"))
	}
	propBits := runIoctl(t, fd, linux.IOR(evIocType, evNRProp, 4), 4)
	if !hasBit(propBits, inputPropPointer) || hasBit(propBits, inputPropDirect) || hasBit(propBits, inputPropButtonpad) {
		t.Fatalf("propBits = %x, want INPUT_PROP_POINTER only", propBits)
	}
	evBits := runIoctl(t, fd, linux.IOR(evIocType, evNRBitBase, 4), 4)
	for _, bit := range []int{evSyn, evKey, evAbs} {
		if !hasBit(evBits, bit) {
			t.Fatalf("touchpad evBits missing %d", bit)
		}
	}
	if hasBit(evBits, evRel) {
		t.Fatal("touchpad unexpectedly advertises EV_REL")
	}
	keyBits := runIoctl(t, fd, linux.IOR(evIocType, evNRBitBase+evKey, (keyMax+8)/8), (keyMax+8)/8)
	for _, bit := range []int{btnTouch, btnToolFinger, btnToolDoubletap, btnToolTripletap, btnToolQuadtap, btnToolQuinttap} {
		if !hasBit(keyBits, bit) {
			t.Fatalf("touchpad keyBits missing %#x", bit)
		}
	}
	for _, forbid := range []int{btnLeft, btnRight, btnMiddle, btnToolPen, 0x150} {
		if hasBit(keyBits, forbid) {
			t.Fatalf("touchpad keyBits unexpectedly sets %#x", forbid)
		}
	}
	absBits := runIoctl(t, fd, linux.IOR(evIocType, evNRBitBase+evAbs, (absMax+8)/8), (absMax+8)/8)
	for _, bit := range []int{absX, absY, absMTSlot, absMTPositionX, absMTPositionY, absMTToolType, absMTTrackingID} {
		if !hasBit(absBits, bit) {
			t.Fatalf("touchpad absBits missing %#x", bit)
		}
	}
	if slot := readAbsInfo(t, fd, absMTSlot); slot.minimum != 0 || slot.maximum != 9 {
		t.Fatalf("ABS_MT_SLOT = %+v, want [0..9]", slot)
	}
	if tid := readAbsInfo(t, fd, absMTTrackingID); tid.minimum != 0 || tid.maximum != 65535 {
		t.Fatalf("ABS_MT_TRACKING_ID = %+v, want [0..65535]", tid)
	}
	if tool := readAbsInfo(t, fd, absMTToolType); tool.minimum != 0 || tool.maximum != mtToolMax {
		t.Fatalf("ABS_MT_TOOL_TYPE = %+v, want [0..%d]", tool, mtToolMax)
	}

	// Host geometry packets must never overwrite DevTouchpad's fixed 100 units/mm resolution.
	hub.UpdateDeviceGeometry(DevTouchpad, 100, 200)
	hub.dispatchPacket(buildGeometryPacket(DevTouchpad, 70, 150))
	for _, code := range []uint16{absX, absY, absMTPositionX, absMTPositionY} {
		info := readAbsInfo(t, fd, code)
		if info.minimum != 0 || info.maximum != 40000 || info.resolution != 100 {
			t.Fatalf("touchpad axis %#x = %+v, want [0..40000] res=100", code, info)
		}
	}

	raw := make([]byte, sizeInputEvent)
	encodeInputEvent(raw, evKey, btnToolQuinttap, 1)
	if err := hub.InjectEvents(DevTouchpad, raw); err != nil {
		t.Fatalf("InjectEvents(DevTouchpad): %v", err)
	}
	got := readAllEvents(t, fd, 1)
	if got[0].etype != evKey || got[0].code != btnToolQuinttap || got[0].value != 1 {
		t.Fatalf("InjectEvents delivered %+v, want BTN_TOOL_QUINTTAP=1", got[0])
	}
}

func TestMaxBatch255EventsAndTruncatedDatagram(t *testing.T) {
	sockPath := shortSocketPath(t, "input")
	listenFD, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("socket: %v", err)
	}
	t.Cleanup(func() { _ = unix.Close(listenFD) })
	if err := unix.Bind(listenFD, &unix.SockaddrUnix{Name: sockPath}); err != nil {
		t.Fatalf("bind: %v", err)
	}
	if err := unix.Listen(listenFD, 2); err != nil {
		t.Fatalf("listen: %v", err)
	}

	accepted := make(chan int, 1)
	go func() {
		if cfd, _, aerr := unix.Accept4(listenFD, unix.SOCK_CLOEXEC); aerr == nil {
			accepted <- cfd
		}
	}()

	hub := NewHub(sockPath, nil, nil)
	t.Cleanup(hub.Close)
	fd := openTestClient(hub.devs[DevStylus])

	var serverFD int
	select {
	case serverFD = <-accepted:
		t.Cleanup(func() { _ = unix.Close(serverFD) })
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for hub connection")
	}

	// Send a full 255-event batch (6124 bytes), exceeding the legacy 64-event buffer.
	fullPkt := make([]byte, inputPacketHeaderBytes+inputMaxEventsPerPacket*sizeInputEvent)
	fullPkt[0] = DevStylus
	fullPkt[1] = inputMaxEventsPerPacket
	for i := range inputMaxEventsPerPacket - 1 {
		off := inputPacketHeaderBytes + i*sizeInputEvent
		encodeInputEvent(fullPkt[off:off+sizeInputEvent], evAbs, absPressure, int32(i+1))
	}
	lastOff := inputPacketHeaderBytes + (inputMaxEventsPerPacket-1)*sizeInputEvent
	encodeInputEvent(fullPkt[lastOff:lastOff+sizeInputEvent], evSyn, synReport, 0)
	if err := unix.Sendmsg(serverFD, fullPkt, nil, nil, 0); err != nil {
		t.Fatalf("Sendmsg(255 events): %v", err)
	}

	got := readAllEvents(t, fd, inputMaxEventsPerPacket)
	for i := range inputMaxEventsPerPacket - 1 {
		if got[i].etype != evAbs || got[i].code != absPressure || got[i].value != int32(i+1) {
			t.Fatalf("event[%d] = %+v, want ABS_PRESSURE=%d", i, got[i], i+1)
		}
	}
	if last := got[inputMaxEventsPerPacket-1]; last.etype != evSyn || last.code != synReport {
		t.Fatalf("last event = %+v, want SYN_REPORT", last)
	}

	// Send an oversized datagram to trigger MSG_TRUNC, followed by a valid 1-event packet.
	oversized := make([]byte, maxInputPacketBytes+sizeInputEvent)
	oversized[0] = DevStylus
	oversized[1] = 1
	encodeInputEvent(oversized[inputPacketHeaderBytes:inputPacketHeaderBytes+sizeInputEvent], evAbs, absDistance, 0x55)
	if err := unix.Sendmsg(serverFD, oversized, nil, nil, 0); err != nil {
		t.Fatalf("Sendmsg(oversized): %v", err)
	}

	followUp := make([]byte, inputPacketHeaderBytes+sizeInputEvent)
	followUp[0] = DevStylus
	followUp[1] = 1
	encodeInputEvent(followUp[inputPacketHeaderBytes:inputPacketHeaderBytes+sizeInputEvent], evKey, btnStylus2, 1)
	if err := unix.Sendmsg(serverFD, followUp, nil, nil, 0); err != nil {
		t.Fatalf("Sendmsg(followUp): %v", err)
	}

	after := readAllEvents(t, fd, 1)
	if after[0].etype != evKey || after[0].code != btnStylus2 || after[0].value != 1 {
		t.Fatalf("post-truncation event = %+v, want BTN_STYLUS2=1 (oversized packet must be dropped)", after[0])
	}
}

func TestRingBuffer4096AndOverflowSynDropped(t *testing.T) {
	if ringCapacity != 4096 {
		t.Fatalf("ringCapacity = %d, want 4096", ringCapacity)
	}
	hub := NewHub("", nil, nil)
	fd := openTestClient(hub.devs[DevGraphicsTablet])

	// Filling up to exact capacity (4096) delivers every event without SYN_DROPPED.
	fill := make([]rawInputEvent, ringCapacity)
	for i := range fill {
		fill[i] = rawInputEvent{etype: evAbs, code: absX, value: int32(i)}
	}
	hub.devs[DevGraphicsTablet].inject(fill)
	got := readAllEvents(t, fd, ringCapacity)
	for i, ev := range got {
		if ev.etype != evAbs || ev.code != absX || ev.value != int32(i) {
			t.Fatalf("exact-capacity event[%d] = %+v, want ABS_X=%d", i, ev, i)
		}
	}

	// Overflowing past ringCapacity drops unread events and prepends EV_SYN/SYN_DROPPED.
	hub.devs[DevGraphicsTablet].inject(fill)
	fresh := []rawInputEvent{
		{etype: evKey, code: btnStylus, value: 1},
		{etype: evAbs, code: absX, value: 12345},
		{etype: evSyn, code: synReport, value: 0},
	}
	hub.devs[DevGraphicsTablet].inject(fresh)

	after := readAllEvents(t, fd, 4)
	if after[0].etype != evSyn || after[0].code != synDropped || after[0].value != 0 {
		t.Fatalf("overflow event[0] = %+v, want EV_SYN/SYN_DROPPED", after[0])
	}
	if after[1].etype != evKey || after[1].code != btnStylus || after[1].value != 1 ||
		after[2].etype != evAbs || after[2].code != absX || after[2].value != 12345 ||
		after[3].etype != evSyn || after[3].code != synReport || after[3].value != 0 {
		t.Fatalf("post-SYN_DROPPED events = %+v", after[1:])
	}

	// Verify kernel state snapshots reflect latest values for libevdev resync.
	keyBits := runIoctl(t, fd, linux.IOR(evIocType, evNRKey, (keyMax+8)/8), (keyMax+8)/8)
	if !hasBit(keyBits, btnStylus) {
		t.Fatal("EVIOCGKEY missing BTN_STYLUS after overflow")
	}
	if gotAbsX := readAbsInfo(t, fd, absX); gotAbsX.value != 12345 {
		t.Fatalf("EVIOCGABS(ABS_X).value = %d, want 12345", gotAbsX.value)
	}
}

func TestPerDeviceGeometryPacketRouting(t *testing.T) {
	hub := NewHub("", nil, nil)
	touchFD := openTestClient(hub.devs[DevTouch])
	stylusFD := openTestClient(hub.devs[DevStylus])
	tabletFD := openTestClient(hub.devs[DevGraphicsTablet])

	initTouchX := readAbsInfo(t, touchFD, absX).resolution
	initTabletX := readAbsInfo(t, tabletFD, absX).resolution

	// Route geometry update exclusively to DevStylus (event4).
	hub.dispatchPacket(buildGeometryPacket(DevStylus, 100, 200))
	if got := readAbsInfo(t, stylusFD, absX).resolution; got != int32((absCoordMax+1)/100) {
		t.Fatalf("stylus ABS_X res = %d, want %d", got, (absCoordMax+1)/100)
	}
	if got := readAbsInfo(t, stylusFD, absY).resolution; got != int32((absCoordMax+1)/200) {
		t.Fatalf("stylus ABS_Y res = %d, want %d", got, (absCoordMax+1)/200)
	}
	if _, leaked := hub.devs[DevStylus].absState[absMTPositionX]; leaked {
		t.Fatal("UpdateDeviceGeometry leaked ABS_MT_POSITION_X onto DevStylus")
	}
	if _, leaked := hub.devs[DevStylus].absState[absMTPositionY]; leaked {
		t.Fatal("UpdateDeviceGeometry leaked ABS_MT_POSITION_Y onto DevStylus")
	}
	if got := readAbsInfo(t, stylusFD, absTiltX).resolution; got != tiltResolution {
		t.Fatalf("stylus ABS_TILT_X res = %d, want %d", got, tiltResolution)
	}
	if got := readAbsInfo(t, touchFD, absX).resolution; got != initTouchX {
		t.Fatalf("touch ABS_X res changed to %d when targeting DevStylus", got)
	}
	if got := readAbsInfo(t, tabletFD, absX).resolution; got != initTabletX {
		t.Fatalf("tablet ABS_X res changed to %d when targeting DevStylus", got)
	}

	// Route geometry update exclusively to DevGraphicsTablet (event5).
	hub.dispatchPacket(buildGeometryPacket(DevGraphicsTablet, 220, 140))
	if got := readAbsInfo(t, tabletFD, absX).resolution; got != int32((absCoordMax+1)/220) {
		t.Fatalf("tablet ABS_X res = %d, want %d", got, (absCoordMax+1)/220)
	}
	if got := readAbsInfo(t, tabletFD, absY).resolution; got != int32((absCoordMax+1)/140) {
		t.Fatalf("tablet ABS_Y res = %d, want %d", got, (absCoordMax+1)/140)
	}
	if _, leaked := hub.devs[DevGraphicsTablet].absState[absMTPositionX]; leaked {
		t.Fatal("UpdateDeviceGeometry leaked ABS_MT_POSITION_X onto DevGraphicsTablet")
	}

	// Route geometry update to DevTouch (event0): updates both legacy and MT axes.
	hub.dispatchPacket(buildGeometryPacket(DevTouch, 80, 160))
	wantTouchX := int32((absCoordMax + 1) / 80)
	wantTouchY := int32((absCoordMax + 1) / 160)
	for _, code := range []uint16{absX, absMTPositionX} {
		if got := readAbsInfo(t, touchFD, code).resolution; got != wantTouchX {
			t.Fatalf("touch axis %#x res = %d, want %d", code, got, wantTouchX)
		}
	}
	for _, code := range []uint16{absY, absMTPositionY} {
		if got := readAbsInfo(t, touchFD, code).resolution; got != wantTouchY {
			t.Fatalf("touch axis %#x res = %d, want %d", code, got, wantTouchY)
		}
	}

	// Out-of-range target_dev_idx, zero dimensions, and non-ABS devices are safe no-ops.
	hub.dispatchPacket(buildGeometryPacket(NumDevices, 100, 100))
	hub.dispatchPacket(buildGeometryPacket(0xff, 100, 100))
	hub.dispatchPacket(buildGeometryPacket(DevStylus, 0, 100))
	hub.dispatchPacket(buildGeometryPacket(DevKeyboard, 100, 100))
	if len(hub.devs[DevKeyboard].absState) != 0 {
		t.Fatalf("DevKeyboard absState = %+v, want empty", hub.devs[DevKeyboard].absState)
	}
}
