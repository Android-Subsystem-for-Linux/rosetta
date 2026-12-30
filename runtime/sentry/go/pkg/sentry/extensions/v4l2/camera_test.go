//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/dbusmock"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

type mockCameraDeviceWire struct {
	CameraIndex       uint32
	Facing            uint32
	SensorOrientation uint32
	MaxWidth          uint32
	MaxHeight         uint32
	MinWidth          uint32
	MinHeight         uint32
	Flags             uint32
	Name              string
	Sizes             []struct {
		Width  uint32
		Height uint32
		MaxFPS uint32
	}
}

type mockCameraServer struct {
	mu            sync.Mutex
	conns         atomic.Int32
	seenConns     map[*dbusmock.Conn]struct{}
	startMode     uint32
	startPixfmt   uint32
	registeredCnt int
	stopped       atomic.Int32
	startErr      unix.Errno
	sendAsyncErr  unix.Errno
}

func startMockCameraServer(t *testing.T, sockPath string) *mockCameraServer {
	t.Helper()
	s := &mockCameraServer{seenConns: make(map[*dbusmock.Conn]struct{})}
	dbusmock.Start(t, sockPath, s.handleDbus)
	return s
}

func (s *mockCameraServer) handleDbus(conn *dbusmock.Conn, _, member string, body []any) ([]any, *dbus.Error) {
	s.mu.Lock()
	if _, ok := s.seenConns[conn]; !ok {
		s.seenConns[conn] = struct{}{}
		s.conns.Add(1)
	}
	s.mu.Unlock()

	switch member {
	case "ListCameras":
		devs := []mockCameraDeviceWire{{
			CameraIndex: 0,
			Facing:      camFacingBack,
			MinWidth:    640,
			MinHeight:   480,
			MaxWidth:    1920,
			MaxHeight:   1080,
			Flags:       camCapFlagHWZeroCopy,
			Name:        "ASL Back Camera",
			Sizes: []struct {
				Width  uint32
				Height uint32
				MaxFPS uint32
			}{
				{Width: 1280, Height: 720, MaxFPS: 60},
				{Width: 640, Height: 480, MaxFPS: 30},
			},
		}}
		return []any{devs}, nil
	case "StartStream":
		s.mu.Lock()
		s.startMode, _ = body[1].(uint32)
		s.startPixfmt, _ = body[2].(uint32)
		startErr := s.startErr
		asyncErr := s.sendAsyncErr
		s.mu.Unlock()
		if startErr != 0 {
			return nil, dbusmock.ErrnoError(startErr, "mock start error")
		}
		if asyncErr != 0 {
			go func() {
				time.Sleep(5 * time.Millisecond)
				_ = conn.Emit(
					cameraObjectPath,
					InterfaceCamera1,
					"StreamError",
					hostdev.DbusErrorPrefix+unix.ErrnoName(asyncErr),
				)
			}()
		}
		return nil, nil
	case "RegisterSlot":
		s.mu.Lock()
		s.registeredCnt++
		s.mu.Unlock()
		return nil, nil
	case "QueueSlot":
		slotIdx, _ := body[0].(uint32)
		go func() {
			_ = conn.Emit(
				cameraObjectPath,
				InterfaceCamera1,
				"FrameReady",
				slotIdx,
				uint32(1280*720*3/2),
				uint32(1280),
				uint32(720),
				uint32(1280),
				uint32(1280),
				uint32(1280*720),
				uint32(7),
				int64(1_500_000_000),
				uint64(41),
				uint64(42),
				uint64(43),
				[]dbus.UnixFD{},
			)
		}()
		return nil, nil
	case "AttachAhbConsumer":
		return []any{uint64(88)}, nil
	case "LeaseSlot":
		return []any{uint64(41), uint64(42), uint64(43), uint32(1280), uint32(720)}, nil
	case "StopStream":
		s.stopped.Add(1)
		return nil, nil
	default:
		return nil, dbusmock.ErrnoError(unix.ENOSYS, "unknown "+member)
	}
}

func newTestCameraFD(dev *CameraDevice) *cameraFD {
	w, h, fps := dev.defaultGeometry()
	return &cameraFD{
		dev:       dev,
		fourcc:    pixFmtNV12,
		width:     w,
		height:    h,
		bpl:       defaultBytesPerLine(pixFmtNV12, w),
		sizeImage: calcFrameSize(pixFmtNV12, w, h),
		fps:       fps,
		color:     colorMetaToV4L2(0, 0, 0, w, h),
	}
}

func TestCameraLazyMetadataAndDeterministicRouting(t *testing.T) {
	sock := filepath.Join(dbusmock.ShortTempDir(t), "camera")
	srv := startMockCameraServer(t, sock)

	infos, err := ProbeCameras(stdcontext.Background(), sock, nil)
	if err != nil || len(infos) != 1 || !infos[0].SupportsHWZeroCopy || len(infos[0].Sizes) != 2 {
		t.Fatalf("ProbeCameras = (%+v, %v)", infos, err)
	}
	connsAfterProbe := srv.conns.Load()

	broker := hostdev.NewAhbBroker()
	dev := NewCameraDevice(sock, 0, infos[0], nil, broker, nil)
	c := newTestCameraFD(dev)
	defer c.Release(context.Background())

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	ctx := context.Background()
	const argOff = 64

	// Metadata ioctls must NEVER dial CameraService.
	if err := c.ioctlGFmt(ctx, mem, hostarch.Addr(argOff)); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("G_FMT invalid type err=%v, want EINVAL", err)
	}
	clear(buf[argOff : argOff+sizeFormat])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlGFmt(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("G_FMT: %v", err)
	}
	if w, h := hostdev.U32At(buf, argOff+offFormatFmt), hostdev.U32At(buf, argOff+offFormatFmt+4); w != 1280 || h != 720 {
		t.Fatalf("default G_FMT = %dx%d, want 1280x720", w, h)
	}

	// ENUM_FRAMEINTERVALS for 1280x720 -> 1/60 at idx 0, 1/30 at idx 1.
	clear(buf[argOff : argOff+sizeFrmIvalEnum])
	hostdev.Put32(buf, argOff+4, pixFmtNV12)
	hostdev.Put32(buf, argOff+8, 1280)
	hostdev.Put32(buf, argOff+12, 720)
	if err := c.ioctlEnumFrameIntervals(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("ENUM_FRAMEINTERVALS: %v", err)
	}
	if hostdev.U32At(buf, argOff+offFrmIvalU) != 1 || hostdev.U32At(buf, argOff+offFrmIvalU+4) != 60 {
		t.Fatalf("interval[0] = %d/%d, want 1/60", hostdev.U32At(buf, argOff+offFrmIvalU), hostdev.U32At(buf, argOff+offFrmIvalU+4))
	}

	// REQBUFS(2) before STREAMON -> still zero new host connections.
	clear(buf[argOff : argOff+sizeRequestBuffers])
	hostdev.Put32(buf, argOff, 2)
	hostdev.Put32(buf, argOff+4, v4l2BufTypeVideoCapture)
	hostdev.Put32(buf, argOff+8, v4l2MemoryMmap)
	if err := c.ioctlReqBufs(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("REQBUFS: %v", err)
	}
	if srv.conns.Load() != connsAfterProbe {
		t.Fatalf("camera opened host early before STREAMON: conns=%d want %d", srv.conns.Load(), connsAfterProbe)
	}

	// Pre-STREAMON EXPBUF sets hasExportedBuf + mutable slot reference without CPU mmap -> STREAMON picks HW_AHB.
	verifyCameraRoutingModes(t, ctx, srv, c, mem, argOff)
}

func verifyCameraRoutingModes(t *testing.T, ctx context.Context, srv *mockCameraServer, c *cameraFD, mem *usermem.BytesIO, argOff int) {
	t.Helper()
	buf := mem.Bytes
	c.hasExportedBuf = true
	slot0Ref := c.slots[0].ref
	slot0Ref.incRef()
	defer slot0Ref.decRef(ctx)
	camBuf := &cameraDmaBufFD{slot: slot0Ref}

	hostdev.Put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOn(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("STREAMON HW_AHB: %v", err)
	}
	srv.mu.Lock()
	if srv.startMode != camStreamModeHWAhb || srv.registeredCnt != 0 {
		t.Fatalf("HW_AHB mode=%d regCnt=%d, want HW_AHB/0", srv.startMode, srv.registeredCnt)
	}
	srv.mu.Unlock()

	// ConfigureMMap while streaming in HW_AHB mode MUST fail with EINVAL.
	opts := &memmap.MMapOpts{Offset: c.slots[0].mmapOffset, Length: c.slots[0].length}
	if err := c.ConfigureMMap(ctx, opts); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("ConfigureMMap in HW_AHB err=%v, want EINVAL", err)
	}

	// Lease on pre-STREAMON exported cameraDmaBufFD works through AhbBroker.
	lease, err := camBuf.EnsureLeasedToPeer("codec:/run/video", func(int, int) (uint64, error) { return 301, nil })
	if err != nil {
		t.Fatalf("EnsureLeasedToPeer: %v", err)
	}
	if lease.PeerChannelID != 301 || lease.PoolID != 41 || lease.BufID != 42 || lease.Generation != 43 {
		t.Fatalf("unexpected camera lease: %+v", lease)
	}

	// STREAMOFF immediately sends StopStream (0 ms stop).
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOff(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("STREAMOFF: %v", err)
	}
	if srv.stopped.Load() != 1 {
		t.Fatalf("stopped count = %d, want 1", srv.stopped.Load())
	}

	// Mixed mmap + EXPBUF must route to CPU_MEMFD and expose CPUMemfdBacking on exported dma-buf.
	c.hasExportedBuf = true
	c.hasCPUMmap = true
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOn(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("STREAMON CPU_MEMFD: %v", err)
	}
	srv.mu.Lock()
	if srv.startMode != camStreamModeCPUMemfd || srv.registeredCnt != 2 {
		t.Fatalf("CPU_MEMFD mode=%d regCnt=%d, want CPU_MEMFD/2", srv.startMode, srv.registeredCnt)
	}
	srv.mu.Unlock()
	if fd, sz, rel, ok := camBuf.CPUMemfdBacking(); !ok || fd < 0 || sz == 0 {
		t.Fatalf("CPUMemfdBacking in CPU_MEMFD mode = (%d, %d, %v), want valid memfd", fd, sz, ok)
	} else if rel != nil {
		rel()
	}
}

func TestCameraPermissionDeniedAndAsyncError(t *testing.T) {
	sock := filepath.Join(dbusmock.ShortTempDir(t), "camera-eacces")
	srv := startMockCameraServer(t, sock)
	srv.startErr = unix.EACCES

	info := CameraInfo{
		CameraIndex:        0,
		Name:               "Denied Camera",
		SupportsHWZeroCopy: true,
		Sizes:              []CameraSize{{Width: 640, Height: 480, MaxFPS: 30}},
	}
	dev := NewCameraDevice(sock, 0, info, nil, nil, nil)
	c := newTestCameraFD(dev)
	defer c.Release(context.Background())

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	ctx := context.Background()
	const argOff = 64

	clear(buf[argOff : argOff+sizeRequestBuffers])
	hostdev.Put32(buf, argOff, 2)
	hostdev.Put32(buf, argOff+4, v4l2BufTypeVideoCapture)
	hostdev.Put32(buf, argOff+8, v4l2MemoryMmap)
	if err := c.ioctlReqBufs(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("REQBUFS: %v", err)
	}
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOn(ctx, mem, hostarch.Addr(argOff)); !linuxerr.Equals(linuxerr.EACCES, err) {
		t.Fatalf("STREAMON denied err=%v, want EACCES", err)
	}
	if c.Readiness(waiter.EventErr)&waiter.EventErr == 0 {
		t.Fatalf("expected POLLERR readiness after EACCES")
	}

	// Async StreamError(dev.asl.Error.EACCES) after stream start must also wake EventErr.
	srv.mu.Lock()
	srv.startErr = 0
	srv.sendAsyncErr = unix.EACCES
	srv.mu.Unlock()
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOn(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("STREAMON async err test: %v", err)
	}
	w, ch := waiter.NewChannelEntry(waiter.EventErr)
	c.EventRegister(&w)
	<-ch
	c.EventUnregister(&w)
	if !linuxerr.Equals(linuxerr.EACCES, c.fatalErr) {
		t.Fatalf("async fatalErr=%v, want EACCES", c.fatalErr)
	}
}

func TestCameraReqBufsAndSFmtRejectedWhileStartingAndCPUBackingPinned(t *testing.T) {
	info := CameraInfo{
		CameraIndex: 0,
		Name:        "Race Camera",
		Sizes:       []CameraSize{{Width: 640, Height: 480, MaxFPS: 30}},
	}
	dev := NewCameraDevice("", 0, info, nil, nil, nil)
	c := newTestCameraFD(dev)
	ctx := context.Background()

	// While STREAMON is in progress (c.starting == true), REQBUFS and S_FMT must fail with EBUSY.
	c.mu.Lock()
	c.starting = true
	c.startDone = make(chan struct{})
	c.mu.Unlock()

	buf := make([]byte, 512)
	mem := &usermem.BytesIO{Bytes: buf}
	hostdev.Put32(buf, 0, 2)
	hostdev.Put32(buf, 4, v4l2BufTypeVideoCapture)
	hostdev.Put32(buf, 8, v4l2MemoryMmap)
	if err := c.ioctlReqBufs(ctx, mem, 0); !linuxerr.Equals(linuxerr.EBUSY, err) {
		t.Fatalf("REQBUFS while starting err = %v, want EBUSY", err)
	}
	clear(buf)
	hostdev.Put32(buf, 0, v4l2BufTypeVideoCapture)
	hostdev.Put32(buf, offFormatFmt+0, 640)
	hostdev.Put32(buf, offFormatFmt+4, 480)
	hostdev.Put32(buf, offFormatFmt+8, pixFmtNV12)
	if err := c.ioctlSetOrTryFmt(ctx, mem, 0, true); !linuxerr.Equals(linuxerr.EBUSY, err) {
		t.Fatalf("S_FMT while starting err = %v, want EBUSY", err)
	}
	c.mu.Lock()
	c.finishStartingLocked()
	c.mu.Unlock()

	// CPUMemfdBacking must pin cpuObj so replacing cpuObj via bindMode cannot close the FD early.
	obj, err := allocMemfdMmapObject("asl-cam-pin", 1, 4096)
	if err != nil {
		t.Fatalf("allocMemfdMmapObject: %v", err)
	}
	defer obj.DecRef(ctx)
	slotRef := newCameraSlotRef(0, "", nil, 640, 480, pixFmtNV12, 4096)
	defer slotRef.decRef(ctx)
	slotRef.bindMode(ctx, nil, false, obj, 640, 480, pixFmtNV12, 4096)
	camBuf := &cameraDmaBufFD{slot: slotRef}
	fd, sz, rel, ok := camBuf.CPUMemfdBacking()
	if !ok || fd < 0 || sz != 4096 || rel == nil {
		t.Fatalf("CPUMemfdBacking = (%d, %d, %v, %v)", fd, sz, rel != nil, ok)
	}
	// Replace cpuObj with nil (HW mode) while caller still holds the pinned FD.
	slotRef.bindMode(ctx, nil, true, nil, 640, 480, pixFmtNV12, 4096)
	var st unix.Stat_t
	if err := unix.Fstat(fd, &st); err != nil {
		rel()
		t.Fatalf("pinned memfd became invalid after bindMode replacement: %v", err)
	}
	rel()
}

type fakeMonoClock struct {
	ktime.SampledClock
	nowNs int64
}

func (f *fakeMonoClock) Now() ktime.Time { return ktime.FromNanoseconds(f.nowNs) }

func TestCameraInputCropSelectionAndMonotonicTimestampAnchor(t *testing.T) {
	clk := &fakeMonoClock{nowNs: 5_000_000_000} // guest boot +5s
	info := CameraInfo{
		CameraIndex: 0,
		Name:        "ASL Back Camera",
		Sizes:       []CameraSize{{Width: 1280, Height: 720, MaxFPS: 30}},
	}
	dev := NewCameraDevice("", 0, info, nil, nil, clk)
	c := newTestCameraFD(dev)
	ctx := context.Background()
	buf := make([]byte, 256)
	mem := &usermem.BytesIO{Bytes: buf}

	// ENUMINPUT / G_INPUT / S_INPUT
	hostdev.Put32(buf, 0, 0)
	if err := c.ioctlEnumInput(ctx, mem, 0); err != nil {
		t.Fatalf("ENUMINPUT(0): %v", err)
	}
	if typ := hostdev.U32At(buf, 36); typ != v4l2InputTypeCamera {
		t.Fatalf("ENUMINPUT type = %d, want %d", typ, v4l2InputTypeCamera)
	}
	hostdev.Put32(buf, 0, 1)
	if err := c.ioctlEnumInput(ctx, mem, 0); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("ENUMINPUT(1) err = %v, want EINVAL", err)
	}
	hostdev.Put32(buf, 0, 99)
	if err := c.ioctlGInput(ctx, mem, 0); err != nil || hostdev.U32At(buf, 0) != 0 {
		t.Fatalf("G_INPUT = (%d, %v), want (0, nil)", hostdev.U32At(buf, 0), err)
	}
	if err := c.ioctlSInput(ctx, mem, 0); err != nil {
		t.Fatalf("S_INPUT(0): %v", err)
	}
	hostdev.Put32(buf, 0, 1)
	if err := c.ioctlSInput(ctx, mem, 0); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("S_INPUT(1) err = %v, want EINVAL", err)
	}

	// CROPCAP + G_SELECTION
	clear(buf)
	hostdev.Put32(buf, 0, v4l2BufTypeVideoCapture)
	if err := c.ioctlCropCap(ctx, mem, 0); err != nil {
		t.Fatalf("CROPCAP: %v", err)
	}
	if w, h := hostdev.U32At(buf, 12), hostdev.U32At(buf, 16); w != 1280 || h != 720 {
		t.Fatalf("CROPCAP bounds = %dx%d, want 1280x720", w, h)
	}
	if num, den := hostdev.U32At(buf, 36), hostdev.U32At(buf, 40); num != 1 || den != 1 {
		t.Fatalf("CROPCAP pixelaspect = %d/%d, want 1/1", num, den)
	}
	clear(buf)
	hostdev.Put32(buf, 0, v4l2BufTypeVideoCapture)
	hostdev.Put32(buf, 4, v4l2SelTgtCropDefault)
	if err := c.ioctlGSelection(ctx, mem, 0); err != nil {
		t.Fatalf("G_SELECTION: %v", err)
	}
	if w, h := hostdev.U32At(buf, offSelectionRect+8), hostdev.U32At(buf, offSelectionRect+12); w != 1280 || h != 720 {
		t.Fatalf("G_SELECTION = %dx%d, want 1280x720", w, h)
	}

	// Host CLOCK_BOOTTIME timestamps (+500_000s) anchor to guest CLOCK_MONOTONIC (+5s)
	// while preserving exact inter-frame sensor deltas (33.333ms).
	const hostBase = int64(500_000_000_000_000)
	ts0 := c.resolveGuestTimestampLocked(hostBase)
	clk.nowNs += 35_000_000
	ts1 := c.resolveGuestTimestampLocked(hostBase + 33_333_000)
	if ts0 != 5_000_000_000 {
		t.Fatalf("ts0 = %d, want 5000000000", ts0)
	}
	if ts1 != 5_033_333_000 {
		t.Fatalf("ts1 = %d, want 5033333000", ts1)
	}
}
