//go:build linux || android

package boot

import (
	"bytes"
	"encoding/binary"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	testIocSetClientCap       = 0x4010640d
	testIocModeGetResources   = 0xc04064a0
	testIocModeGetConnector   = 0xc05064a7
	testIocModeGetPropBlob    = 0xc01064ac
	testIocModeCreateDumb     = 0xc02064b2
	testIocModeGetPlaneRes    = 0xc01064b5
	testIocModeGetPlane       = 0xc02064b6
	testIocModeAddFB2         = 0xc06864b8
	testIocModeObjGetProps    = 0xc02064b9
	testIocModeAtomic         = 0xc03864bc
	testIocModeCreatePropBlob = 0xc01064bd
	testIocModeRmFB           = 0xc00464af
	testIocEviocGName64       = 0x80404506
	testIocEviocGId           = 0x80084502
	testIocEviocGProp4        = 0x80044509
	testIocEviocGMTSlots      = 0x802c450a
	testIocEviocGAbsX         = 0x80184540
	testIocEviocSClockID      = 0x400445a0
)

type mockKmsServer struct {
	sockPath string
	mu       sync.Mutex
	connFD   int
	lastFB   uint32
	commits  chan uint64
	stop     chan struct{}
}

func startMockKmsServer(t *testing.T, sockPath string) *mockKmsServer {
	t.Helper()
	fd := listenSeqpacket(t, sockPath)
	srv := &mockKmsServer{
		sockPath: sockPath,
		connFD:   -1,
		commits:  make(chan uint64, 8),
		stop:     make(chan struct{}),
	}
	go srv.acceptLoop(fd)
	t.Cleanup(func() {
		close(srv.stop)
		_ = unix.Shutdown(fd, unix.SHUT_RDWR)
		_ = unix.Close(fd)
		srv.mu.Lock()
		if srv.connFD >= 0 {
			_ = unix.Close(srv.connFD)
			srv.connFD = -1
		}
		srv.mu.Unlock()
	})
	return srv
}

func (s *mockKmsServer) acceptLoop(listenFD int) {
	for {
		cfd, _, err := unix.Accept4(listenFD, unix.SOCK_CLOEXEC)
		if err != nil {
			return
		}
		s.mu.Lock()
		s.connFD = cfd
		s.mu.Unlock()
		go s.serveConn(cfd)
	}
}

func (s *mockKmsServer) serveConn(fd int) {
	buf := make([]byte, 8192)
	oob := make([]byte, unix.CmsgSpace(8*4))
	for {
		n, rfds, err := recvSeqpacketMsg(fd, buf, oob)
		for _, f := range rfds {
			_ = unix.Close(f)
		}
		if err != nil || n < 16 {
			return
		}
		op := binary.LittleEndian.Uint32(buf[0:4])
		reqID := binary.LittleEndian.Uint32(buf[4:8])
		switch op {
		case 1: // GET_DISPLAY_INFO
			resp := make([]byte, 16+32+8)
			binary.LittleEndian.PutUint32(resp[0:4], op)
			binary.LittleEndian.PutUint32(resp[4:8], reqID)
			binary.LittleEndian.PutUint32(resp[12:16], 40)
			binary.LittleEndian.PutUint32(resp[16:20], 1080)
			binary.LittleEndian.PutUint32(resp[20:24], 2400)
			binary.LittleEndian.PutUint32(resp[24:28], 120000)
			binary.LittleEndian.PutUint32(resp[28:32], 68)
			binary.LittleEndian.PutUint32(resp[32:36], 152)
			binary.LittleEndian.PutUint32(resp[36:40], 1)
			binary.LittleEndian.PutUint32(resp[40:44], 1)
			binary.LittleEndian.PutUint32(resp[44:48], 2)
			binary.LittleEndian.PutUint32(resp[48:52], 0x34325258) // XR24
			binary.LittleEndian.PutUint32(resp[52:56], 0x34325241) // AR24
			_ = unix.Sendmsg(fd, resp, nil, nil, 0)
		case 2: // ADD_FB
			s.mu.Lock()
			s.lastFB = binary.LittleEndian.Uint32(buf[16:20])
			s.mu.Unlock()
			var resp [16]byte
			binary.LittleEndian.PutUint32(resp[0:4], op)
			binary.LittleEndian.PutUint32(resp[4:8], reqID)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 3, 5, 6: // RM_FB, WAIT_VBLANK, DIRTY_FB
			var resp [16]byte
			binary.LittleEndian.PutUint32(resp[0:4], op)
			binary.LittleEndian.PutUint32(resp[4:8], reqID)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 4: // ATOMIC_COMMIT
			commitID := binary.LittleEndian.Uint64(buf[16:24])
			var resp [16]byte
			binary.LittleEndian.PutUint32(resp[0:4], op)
			binary.LittleEndian.PutUint32(resp[4:8], reqID)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
			s.commits <- commitID
		case 7: // ATTACH_AHB_PRODUCER
			var resp [16 + 8]byte
			binary.LittleEndian.PutUint32(resp[0:4], op)
			binary.LittleEndian.PutUint32(resp[4:8], reqID)
			binary.LittleEndian.PutUint32(resp[12:16], 8)
			binary.LittleEndian.PutUint64(resp[16:24], 77)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 8: // IMPORT_EXTERNAL_AHB
			if n < 16+48 {
				return
			}
			bufID := binary.LittleEndian.Uint64(buf[16+16 : 16+24])
			cbHandle := binary.LittleEndian.Uint32(buf[16+44 : 16+48])
			if cbHandle == 0 {
				cbHandle = 0xC0000000 + uint32(bufID)
			}
			var resp [16 + 8]byte
			binary.LittleEndian.PutUint32(resp[0:4], op)
			binary.LittleEndian.PutUint32(resp[4:8], reqID)
			binary.LittleEndian.PutUint32(resp[12:16], 8)
			binary.LittleEndian.PutUint32(resp[16:20], cbHandle)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 9: // RELEASE_EXTERNAL_AHB
			var resp [16]byte
			binary.LittleEndian.PutUint32(resp[0:4], op)
			binary.LittleEndian.PutUint32(resp[4:8], reqID)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		}
	}
}

func (s *mockKmsServer) sendFlipComplete(t *testing.T, commitID, seq uint64, presentFenceFD int) {
	t.Helper()
	s.mu.Lock()
	fd := s.connFD
	s.mu.Unlock()
	var msg [16 + 24]byte
	binary.LittleEndian.PutUint32(msg[0:4], 102) // kmsEventFlipComplete
	binary.LittleEndian.PutUint32(msg[12:16], 24)
	binary.LittleEndian.PutUint64(msg[16:24], commitID)
	binary.LittleEndian.PutUint64(msg[24:32], seq)
	binary.LittleEndian.PutUint64(msg[32:40], uint64(time.Now().UnixNano()))
	var oob []byte
	if presentFenceFD >= 0 {
		oob = unix.UnixRights(presentFenceFD)
	}
	if err := unix.Sendmsg(fd, msg[:], oob, nil, 0); err != nil {
		t.Fatalf("sendFlipComplete: %v", err)
	}
}

func (s *mockKmsServer) sendHotplug(t *testing.T, w, h uint32) {
	t.Helper()
	s.mu.Lock()
	fd := s.connFD
	s.mu.Unlock()
	msg := make([]byte, 16+32+4)
	binary.LittleEndian.PutUint32(msg[0:4], 101) // kmsEventDisplayChanged
	binary.LittleEndian.PutUint32(msg[12:16], 36)
	binary.LittleEndian.PutUint32(msg[16:20], w)
	binary.LittleEndian.PutUint32(msg[20:24], h)
	binary.LittleEndian.PutUint32(msg[24:28], 120000)
	binary.LittleEndian.PutUint32(msg[28:32], 152)
	binary.LittleEndian.PutUint32(msg[32:36], 68)
	binary.LittleEndian.PutUint32(msg[36:40], 2)
	binary.LittleEndian.PutUint32(msg[40:44], 1)
	binary.LittleEndian.PutUint32(msg[44:48], 1)
	binary.LittleEndian.PutUint32(msg[48:52], 0x34325258)
	if err := unix.Sendmsg(fd, msg, nil, nil, 0); err != nil {
		t.Fatalf("sendHotplug: %v", err)
	}
}

func startMockInputServer(t *testing.T, sockPath string) chan int {
	t.Helper()
	fd := listenSeqpacket(t, sockPath)
	accepted := make(chan int, 1)
	go func() {
		cfd, _, err := unix.Accept4(fd, unix.SOCK_CLOEXEC)
		if err == nil {
			accepted <- cfd
		}
	}()
	t.Cleanup(func() {
		_ = unix.Shutdown(fd, unix.SHUT_RDWR)
		_ = unix.Close(fd)
		select {
		case cfd := <-accepted:
			_ = unix.Close(cfd)
		default:
		}
	})
	return accepted
}

func TestKMSAtomicCommitHotplugAndVInput(t *testing.T) {
	srv := startMockKumquatServer(t)
	dir := filepath.Dir(srv.sockPath)
	kmsSrv := startMockKmsServer(t, filepath.Join(dir, "kms"))
	inputCh := startMockInputServer(t, filepath.Join(dir, "input"))

	r, ctx, root, task := stageTestRuntime(
		t,
		"kms-vinput-probe",
		map[string]string{"dev.asl.virtgpu.socket": srv.sockPath},
		[]specs.Mount{
			{Destination: "/dev", Type: "tmpfs"},
			// Explicit /run tmpfs must NOT shadow post-mounted /run/udev/data.
			{Destination: "/run", Type: "tmpfs"},
		},
		nil,
	)
	vfsObj := r.Kernel.VFS()

	// 1. Verify /run/udev/{control,data,tags} survived `--tmpfs /run`
	// and sysfs reports live 1080x2400 mode.
	for _, p := range []string{
		"/run/udev/control",
		"/run/udev/tags/seat/c226:0",
		"/run/udev/tags/master-of-seat/c226:0",
		"/run/udev/tags/seat/c13:64",
		"/run/udev/tags/seat/c13:68",
		"/run/udev/tags/seat/c13:69",
		"/run/udev/tags/seat/c13:70",
	} {
		if _, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, p); err != nil {
			t.Fatalf("%s missing: %v", p, err)
		}
	}
	modes, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/devices/platform/virtio_gpu/drm/card0/card0-DSI-1/modes")
	if err != nil || modes != "1080x2400\n2400x1080\n" {
		t.Fatalf("initial sysfs modes = %q, err=%v", modes, err)
	}
	for _, tc := range []struct{ path, want string }{
		{"/run/udev/data/c13:65", "E:ID_INPUT_KEY=1\n"},
		{"/run/udev/data/c13:68", "E:ID_INPUT_TABLET=1\n"},
		{"/run/udev/data/c13:69", "E:ID_INPUT_TABLET=1\n"},
		{"/run/udev/data/c13:70", "E:ID_INPUT_TOUCHPAD=1\n"},
	} {
		udevData, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, tc.path)
		if err != nil || !strings.Contains(udevData, tc.want) || strings.Contains(udevData, "LIBINPUT_DEVICE_GROUP") {
			t.Fatalf("%s = %q, err=%v", tc.path, udevData, err)
		}
	}

	// 2. Open /dev/dri/card0, enable ATOMIC + CURSOR_PLANE_HOTSPOT, enumerate connector + EDID.
	cardFD, err := vfsObj.OpenAt(task, r.TaskCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/dev/dri/card0"),
	}, &vfs.OpenOptions{Flags: linux.O_RDWR | linux.O_NONBLOCK})
	if err != nil {
		t.Fatalf("open /dev/dri/card0: %v", err)
	}
	defer cardFD.DecRef(task)

	buf := make([]byte, 8192)
	mem := &usermem.BytesIO{Bytes: buf}
	const argOff = 64

	for _, capID := range []uint64{3, 6} { // ATOMIC, CURSOR_PLANE_HOTSPOT
		clear(buf[argOff : argOff+16])
		binary.LittleEndian.PutUint64(buf[argOff:argOff+8], capID)
		binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], 1)
		invokeIoctl(t, task, cardFD, mem, testIocSetClientCap, testAddr(argOff))
	}

	// GETPLANERESOURCES -> 4 planes.
	clear(buf[argOff : argOff+16])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 8)
	invokeIoctl(t, task, cardFD, mem, testIocModeGetPlaneRes, testAddr(argOff))
	if got := binary.LittleEndian.Uint32(buf[argOff+8 : argOff+12]); got != 4 {
		t.Fatalf("count_planes = %d, want 4", got)
	}
	primaryPlaneID := binary.LittleEndian.Uint32(buf[512:516])

	// GETCONNECTOR -> 2 modes (1080x2400 + rotated 2400x1080) and valid 128-byte EDID blob.
	clear(buf[argOff : argOff+80])
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(1024)))  // modes_ptr
	binary.LittleEndian.PutUint64(buf[argOff+16:argOff+24], uint64(testAddr(1536))) // props_ptr
	binary.LittleEndian.PutUint64(buf[argOff+24:argOff+32], uint64(testAddr(2048))) // prop_values_ptr
	binary.LittleEndian.PutUint32(buf[argOff+32:argOff+36], 2)                      // count_modes
	binary.LittleEndian.PutUint32(buf[argOff+36:argOff+40], 16)                     // count_props
	binary.LittleEndian.PutUint32(buf[argOff+48:argOff+52], 31)                     // connector_id
	invokeIoctl(t, task, cardFD, mem, testIocModeGetConnector, testAddr(argOff))
	modeW := binary.LittleEndian.Uint16(buf[1024+4 : 1024+6])
	modeH := binary.LittleEndian.Uint16(buf[1024+14 : 1024+16])
	if modeW != 1080 || modeH != 2400 {
		t.Fatalf("connector mode = %dx%d, want 1080x2400", modeW, modeH)
	}
	edidRaw, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/devices/platform/virtio_gpu/drm/card0/card0-DSI-1/edid")
	if err != nil || len(edidRaw) != 128 {
		t.Fatalf("sysfs edid len=%d err=%v", len(edidRaw), err)
	}
	var edidSum byte
	for i := range 128 {
		edidSum += edidRaw[i]
	}
	if edidSum != 0 {
		t.Fatalf("EDID checksum sum = %d, want 0", edidSum)
	}
	if maxPixClk := edidRaw[90+9]; maxPixClk != 150 {
		t.Fatalf("EDID range descriptor max pixel clock = %d (x10MHz), want 150", maxPixClk)
	}

	// 3. Create dumb buffer -> ADDFB2 -> CREATEPROPBLOB(mode) -> MODE_ATOMIC(NONBLOCK|ALLOW_MODESET|PAGE_FLIP_EVENT + OUT_FENCE_PTR).
	clear(buf[argOff : argOff+32])
	binary.LittleEndian.PutUint32(buf[argOff+0:argOff+4], 2400)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 1080)
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 32)
	invokeIoctl(t, task, cardFD, mem, testIocModeCreateDumb, testAddr(argOff))
	dumbHandle := binary.LittleEndian.Uint32(buf[argOff+16 : argOff+20])
	dumbPitch := binary.LittleEndian.Uint32(buf[argOff+20 : argOff+24])

	clear(buf[argOff : argOff+104])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 1080)
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 2400)
	binary.LittleEndian.PutUint32(buf[argOff+12:argOff+16], 0x34325258) // XR24
	binary.LittleEndian.PutUint32(buf[argOff+20:argOff+24], dumbHandle)
	binary.LittleEndian.PutUint32(buf[argOff+36:argOff+40], dumbPitch)
	invokeIoctl(t, task, cardFD, mem, testIocModeAddFB2, testAddr(argOff))
	fbID := binary.LittleEndian.Uint32(buf[argOff : argOff+4])
	if fbID == 0 {
		t.Fatal("ADDFB2 returned fb_id 0")
	}

	// Create MODE_ID blob from connector mode at buf[1024..1024+68].
	clear(buf[argOff : argOff+16])
	binary.LittleEndian.PutUint64(buf[argOff+0:argOff+8], uint64(testAddr(1024)))
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 68)
	invokeIoctl(t, task, cardFD, mem, testIocModeCreatePropBlob, testAddr(argOff))
	modeBlobID := binary.LittleEndian.Uint32(buf[argOff+12 : argOff+16])

	// Pack MODE_ATOMIC arrays at buf[3072..].
	const outFenceOff = 4000
	binary.LittleEndian.PutUint32(buf[outFenceOff:outFenceOff+4], 0xffffffff)
	objsOff := 3072
	countsOff := 3136
	propsOff := 3200
	valsOff := 3456
	putU32 := func(off int, v uint32) { binary.LittleEndian.PutUint32(buf[off:off+4], v) }
	putU64 := func(off int, v uint64) { binary.LittleEndian.PutUint64(buf[off:off+8], v) }

	// Objects: Connector(31), CRTC(33), PrimaryPlane(40).
	putU32(objsOff+0, 31)
	putU32(objsOff+4, 33)
	putU32(objsOff+8, primaryPlaneID)
	putU32(countsOff+0, 1)
	putU32(countsOff+4, 3)
	putU32(countsOff+8, 10)
	// Props & values.
	propList := []struct {
		id  uint32
		val uint64
	}{
		{1, 33},                            // Conn CRTC_ID
		{7, 1},                             // CRTC ACTIVE
		{8, uint64(modeBlobID)},            // CRTC MODE_ID
		{9, uint64(testAddr(outFenceOff))}, // CRTC OUT_FENCE_PTR
		{11, uint64(fbID)},                 // Plane FB_ID
		{12, 33},                           // Plane CRTC_ID
		{13, 0},                            // SRC_X
		{14, 0},                            // SRC_Y
		{15, 1080 << 16},                   // SRC_W
		{16, 2400 << 16},                   // SRC_H
		{17, 0},                            // CRTC_X
		{18, 0},                            // CRTC_Y
		{19, 1080},                         // CRTC_W
		{20, 2400},                         // CRTC_H
	}
	for i, p := range propList {
		putU32(propsOff+i*4, p.id)
		putU64(valsOff+i*8, p.val)
	}
	clear(buf[argOff : argOff+56])
	putU32(argOff+0, 0x0001|0x0200|0x0400) // PAGE_FLIP_EVENT | NONBLOCK | ALLOW_MODESET
	putU32(argOff+4, 3)
	putU64(argOff+8, uint64(testAddr(objsOff)))
	putU64(argOff+16, uint64(testAddr(countsOff)))
	putU64(argOff+24, uint64(testAddr(propsOff)))
	putU64(argOff+32, uint64(testAddr(valsOff)))
	putU64(argOff+48, 0xdeadbeef1234)
	invokeIoctl(t, task, cardFD, mem, testIocModeAtomic, testAddr(argOff))

	outFenceFDNum := int32(binary.LittleEndian.Uint32(buf[outFenceOff : outFenceOff+4]))
	outFenceFile := task.GetFile(outFenceFDNum)
	if outFenceFile == nil {
		t.Fatalf("OUT_FENCE_PTR did not install sync_file fd %d", outFenceFDNum)
	}
	defer outFenceFile.DecRef(task)
	if outFenceFile.Readiness(waiter.ReadableEvents) != 0 {
		t.Fatal("OUT_FENCE_PTR must start unsignaled before host present")
	}

	// Overlapping NONBLOCK commit must fail with EBUSY.
	var overlapArgs arch.SyscallArguments
	overlapArgs[1].Value = testIocModeAtomic
	overlapArgs[2].Value = uintptr(testAddr(argOff))
	if _, err := cardFD.Ioctl(task, mem, 0, overlapArgs); !linuxerr.Equals(linuxerr.EBUSY, err) {
		t.Fatalf("overlapping NONBLOCK atomic err = %v, want EBUSY", err)
	}

	// Host completes flip with a mock presentFence eventfd.
	commitID := <-kmsSrv.commits
	presentEfd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("eventfd: %v", err)
	}
	kmsSrv.sendFlipComplete(t, commitID, 42, presentEfd)
	// Signal presentEfd and verify OUT_FENCE_PTR becomes readable.
	var one [8]byte
	binary.LittleEndian.PutUint64(one[:], 1)
	_, _ = unix.Write(presentEfd, one[:])
	_ = unix.Close(presentEfd)

	deadline := time.Now().Add(2 * time.Second)
	for cardFD.Readiness(waiter.ReadableEvents) == 0 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}
	var evBuf [64]byte
	n, err := cardFD.Read(task, usermem.BytesIOSequence(evBuf[:]), vfs.ReadOptions{})
	if err != nil || n != 32 {
		t.Fatalf("cardFD.Read = (%d, %v), want (32, nil)", n, err)
	}
	if evType := binary.LittleEndian.Uint32(evBuf[0:4]); evType != 2 {
		t.Fatalf("drm event type = %d, want 2 (FLIP_COMPLETE)", evType)
	}
	if ud := binary.LittleEndian.Uint64(evBuf[8:16]); ud != 0xdeadbeef1234 {
		t.Fatalf("drm event user_data = %#x, want 0xdeadbeef1234", ud)
	}
	for outFenceFile.Readiness(waiter.ReadableEvents) == 0 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}
	if outFenceFile.Readiness(waiter.ReadableEvents) == 0 {
		t.Fatal("OUT_FENCE_PTR did not signal after presentFence became ready")
	}

	// 4. Hotplug display rotation -> dynamic sysfs modes updates immediately.
	kmsSrv.sendHotplug(t, 2400, 1080)
	for time.Now().Before(deadline) {
		m, _ := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/devices/platform/virtio_gpu/drm/card0/card0-DSI-1/modes")
		if m == "2400x1080\n1080x2400\n" {
			break
		}
		time.Sleep(5 * time.Millisecond)
	}
	modes, _ = readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/devices/platform/virtio_gpu/drm/card0/card0-DSI-1/modes")
	if modes != "2400x1080\n1080x2400\n" {
		t.Fatalf("post-hotplug sysfs modes = %q, want 2400x1080\\n1080x2400\\n", modes)
	}

	// 5. Verify vinput /dev/input/event0..6 + real SYSFS_MAGIC + host packet injection.
	for i := range 7 {
		p := filepath.Join("/dev/input", "event"+string(rune('0'+i)))
		st, err := vfsObj.StatAt(ctx, r.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(p)}, &vfs.StatOptions{})
		if err != nil || st.RdevMajor != 13 || st.RdevMinor != uint32(64+i) {
			t.Fatalf("stat %s: st=%+v err=%v", p, st, err)
		}
	}
	sfs, err := vfsObj.StatFSAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:               root,
		Start:              root,
		Path:               fspath.Parse("/sys/devices/virtual/input/input6/event6"),
		FollowFinalSymlink: true,
	})
	if err != nil || sfs.Type != linux.SYSFS_MAGIC {
		t.Fatalf("vinput StatFS = %#x, %v; want SYSFS_MAGIC", sfs.Type, err)
	}

	ev0, err := vfsObj.OpenAt(task, r.TaskCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/dev/input/event0"),
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_NONBLOCK})
	if err != nil {
		t.Fatalf("open /dev/input/event0: %v", err)
	}
	defer ev0.DecRef(task)

	clear(buf[argOff : argOff+64])
	invokeIoctl(t, task, ev0, mem, testIocEviocGName64, testAddr(argOff))
	if !bytes.HasPrefix(buf[argOff:], []byte("asl-touchscreen\x00")) {
		t.Fatalf("EVIOCGNAME(event0) = %q", string(bytes.TrimRight(buf[argOff:argOff+32], "\x00")))
	}

	for _, tc := range []struct {
		path      string
		wantName  string
		wantProp  byte
		wantMax   int32
		wantRes   int32
		checkKeys bool
	}{
		{"/dev/input/event4", "asl-stylus", 1 << 1, 65535, 0, false},          // INPUT_PROP_DIRECT
		{"/dev/input/event5", "asl-graphics-tablet", 1 << 0, 65535, 0, false}, // INPUT_PROP_POINTER
		{"/dev/input/event6", "asl-touchpad", 1 << 0, 40000, 100, true},       // INPUT_PROP_POINTER only
	} {
		evFD, err := vfsObj.OpenAt(task, r.TaskCreds, &vfs.PathOperation{
			Root: root, Start: root, Path: fspath.Parse(tc.path),
		}, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_NONBLOCK})
		if err != nil {
			t.Fatalf("open %s: %v", tc.path, err)
		}
		clear(buf[argOff : argOff+64])
		invokeIoctl(t, task, evFD, mem, testIocEviocGName64, testAddr(argOff))
		if !bytes.HasPrefix(buf[argOff:], append([]byte(tc.wantName), 0)) {
			t.Fatalf("EVIOCGNAME(%s) = %q, want %q", tc.path, bytes.TrimRight(buf[argOff:argOff+32], "\x00"), tc.wantName)
		}
		clear(buf[argOff : argOff+4])
		invokeIoctl(t, task, evFD, mem, testIocEviocGProp4, testAddr(argOff))
		if buf[argOff] != tc.wantProp {
			t.Fatalf("EVIOCGPROP(%s) = %#x, want %#x", tc.path, buf[argOff], tc.wantProp)
		}
		clear(buf[argOff : argOff+24])
		invokeIoctl(t, task, evFD, mem, testIocEviocGAbsX, testAddr(argOff))
		gotMax := int32(binary.LittleEndian.Uint32(buf[argOff+8 : argOff+12]))
		gotRes := int32(binary.LittleEndian.Uint32(buf[argOff+20 : argOff+24]))
		if gotMax != tc.wantMax || (tc.wantRes > 0 && gotRes != tc.wantRes) || (tc.wantRes == 0 && gotRes <= 0) {
			t.Fatalf("EVIOCGABS(ABS_X) on %s = (max=%d, res=%d), want (max=%d, res=%d)", tc.path, gotMax, gotRes, tc.wantMax, tc.wantRes)
		}
		if tc.checkKeys {
			clear(buf[argOff : argOff+96])
			invokeIoctl(t, task, evFD, mem, linux.IOR('E', 0x20+1, 96), testAddr(argOff))
			for _, bit := range []int{0x145, 0x148, 0x14a, 0x14d, 0x14e, 0x14f} {
				if buf[argOff+bit/8]&(1<<(uint(bit)%8)) == 0 {
					t.Fatalf("EVIOCGBIT(EV_KEY) on %s missing %#x", tc.path, bit)
				}
			}
			if buf[argOff+0x110/8]&(1<<(0x110%8)) != 0 {
				t.Fatalf("EVIOCGBIT(EV_KEY) on %s unexpectedly advertises BTN_LEFT", tc.path)
			}
		}
		evFD.DecRef(task)
	}

	// Inject a touch SYN packet from host mock input server and verify read(24B).
	select {
	case hostInputFD := <-inputCh:
		var pkt [4 + 24]byte
		pkt[0] = 0                                         // DevTouch
		pkt[1] = 1                                         // 1 event
		binary.LittleEndian.PutUint16(pkt[4+16:4+18], 1)   // EV_KEY
		binary.LittleEndian.PutUint16(pkt[4+18:4+20], 330) // BTN_TOUCH
		binary.LittleEndian.PutUint32(pkt[4+20:4+24], 1)   // pressed
		if err := unix.Sendmsg(hostInputFD, pkt[:], nil, nil, 0); err != nil {
			t.Fatalf("send input packet: %v", err)
		}
		for ev0.Readiness(waiter.ReadableEvents) == 0 && time.Now().Before(deadline) {
			time.Sleep(5 * time.Millisecond)
		}
		var rawEv [24]byte
		rn, err := ev0.Read(task, usermem.BytesIOSequence(rawEv[:]), vfs.ReadOptions{})
		if err != nil || rn != 24 {
			t.Fatalf("ev0.Read = (%d, %v), want (24, nil)", rn, err)
		}
		if binary.LittleEndian.Uint16(rawEv[18:20]) != 330 || binary.LittleEndian.Uint32(rawEv[20:24]) != 1 {
			t.Fatalf("unexpected input_event bytes: %x", rawEv)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for vinput hub to connect to mock input server")
	}
}
