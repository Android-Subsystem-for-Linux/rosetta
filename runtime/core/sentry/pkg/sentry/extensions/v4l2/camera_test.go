//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"errors"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

type mockCameraServer struct {
	mu            sync.Mutex
	conns         atomic.Int32
	startMode     uint32
	startPixfmt   uint32
	registeredCnt int
	stopped       atomic.Int32
	startErr      int32
	sendAsyncErr  int32
}

func startMockCameraServer(t *testing.T, sockPath string) *mockCameraServer {
	t.Helper()
	s := &mockCameraServer{}
	startTestSeqpacketServer(t, sockPath, s.serveConn)
	return s
}

func (s *mockCameraServer) serveConn(fd int) {
	s.conns.Add(1)
	buf := make([]byte, 8192)
	for {
		n, fds, err := recvTestSeqpacket(fd, buf)
		hostdev.CloseFDs(fds)
		if err != nil || n < camMsgHdrSize {
			return
		}
		op := u32At(buf, camOffOpcode)
		seq := u32At(buf, camOffSeq)
		switch op {
		case camCmdListCameras:
			replyMockCameraList(fd, seq)
		case camCmdStartStream:
			s.mu.Lock()
			s.startMode = u32At(buf, camStartOffMode)
			s.startPixfmt = u32At(buf, camStartOffPixfmt)
			status := s.startErr
			asyncErr := s.sendAsyncErr
			s.mu.Unlock()
			sendCamOK(fd, seq, status)
			if status == 0 && asyncErr != 0 {
				var ev [camEvtErrorSize]byte
				put32(ev[:], camOffOpcode, camEvtError)
				put32(ev[:], camEvtErrOffErrno, uint32(asyncErr))
				_ = unix.Sendmsg(fd, ev[:], nil, nil, 0)
			}
		case camCmdRegisterSlot:
			s.mu.Lock()
			s.registeredCnt++
			s.mu.Unlock()
			sendCamOK(fd, seq, 0)
		case camCmdQueueSlot:
			slotIdx := u32At(buf, camSlotOffIndex)
			var ev [camEvtFrameReadySize]byte
			put32(ev[:], camOffOpcode, camEvtFrameReady)
			put32(ev[:], camEvtFrameOffSlotIndex, slotIdx)
			put32(ev[:], camEvtFrameOffBytesUsed, 1280*720*3/2)
			put32(ev[:], camEvtFrameOffWidth, 1280)
			put32(ev[:], camEvtFrameOffHeight, 720)
			put32(ev[:], camEvtFrameOffSequence, 7)
			putI64(ev[:], camEvtFrameOffTimestampNs, 1_500_000_000)
			put64(ev[:], camEvtFrameOffPoolID, 41)
			put64(ev[:], camEvtFrameOffBufID, 42)
			put64(ev[:], camEvtFrameOffGeneration, 43)
			_ = unix.Sendmsg(fd, ev[:], nil, nil, 0)
		case camCmdAttachAhbConsumer:
			var resp [camRespPeerIDSize]byte
			put32(resp[:], camOffOpcode, camRespPeerID)
			put32(resp[:], camOffSeq, seq)
			put64(resp[:], camRespPeerIDOffPeerID, 88)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case camCmdLeaseSlot:
			var resp [camRespLeaseSize]byte
			put32(resp[:], camOffOpcode, camRespLease)
			put32(resp[:], camOffSeq, seq)
			put64(resp[:], camRespLeaseOffPoolID, 41)
			put64(resp[:], camRespLeaseOffBufID, 42)
			put64(resp[:], camRespLeaseOffGeneration, 43)
			put32(resp[:], camRespLeaseOffWidth, 1280)
			put32(resp[:], camRespLeaseOffHeight, 720)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case camCmdStopStream:
			s.stopped.Add(1)
			sendCamOK(fd, seq, 0)
		}
	}
}

func replyMockCameraList(fd int, seq uint32) {
	var resp [camRespListHdrSize + camDeviceInfoSize]byte
	put32(resp[:], camOffOpcode, camRespCameras)
	put32(resp[:], camOffSeq, seq)
	put32(resp[:], camRespListOffCount, 1)
	off := camRespListHdrSize
	put32(resp[:], off+camDevOffCameraIndex, 0)
	put32(resp[:], off+camDevOffFacing, camFacingBack)
	put32(resp[:], off+camDevOffMinWidth, 640)
	put32(resp[:], off+camDevOffMinHeight, 480)
	put32(resp[:], off+camDevOffMaxWidth, 1920)
	put32(resp[:], off+camDevOffMaxHeight, 1080)
	put32(resp[:], off+camDevOffNumSizes, 2)
	put32(resp[:], off+camDevOffFlags, camCapFlagHWZeroCopy)
	copy(resp[off+camDevOffName:off+camDevOffName+camNameLen], "ASL Back Camera")
	s0 := off + camDevOffSizes
	put32(resp[:], s0+camSizeOffWidth, 1280)
	put32(resp[:], s0+camSizeOffHeight, 720)
	put32(resp[:], s0+camSizeOffMaxFPS, 60)
	s1 := s0 + camSizeWireSize
	put32(resp[:], s1+camSizeOffWidth, 640)
	put32(resp[:], s1+camSizeOffHeight, 480)
	put32(resp[:], s1+camSizeOffMaxFPS, 30)
	_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
}

func sendCamOK(fd int, seq uint32, status int32) {
	var resp [camRespOKSize]byte
	put32(resp[:], camOffOpcode, camRespOK)
	put32(resp[:], camOffSeq, seq)
	put32(resp[:], camRespOKOffStatus, uint32(status))
	_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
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
	sock := filepath.Join(t.TempDir(), "camera")
	srv := startMockCameraServer(t, sock)

	infos, err := ProbeCameras(stdcontext.Background(), sock, nil)
	if err != nil || len(infos) != 1 || !infos[0].SupportsHWZeroCopy || len(infos[0].Sizes) != 2 {
		t.Fatalf("ProbeCameras = (%+v, %v)", infos, err)
	}
	connsAfterProbe := srv.conns.Load()

	broker := hostdev.NewAhbBroker()
	dev := NewCameraDevice(sock, 0, infos[0], nil, broker)
	c := newTestCameraFD(dev)
	defer c.Release(context.Background())

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	ctx := context.Background()
	const argOff = 64

	// Metadata ioctls must NEVER dial CameraTrade.
	if err := c.ioctlGFmt(ctx, mem, hostarch.Addr(argOff)); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("G_FMT invalid type err=%v, want EINVAL", err)
	}
	clear(buf[argOff : argOff+sizeFormat])
	put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlGFmt(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("G_FMT: %v", err)
	}
	if w, h := u32At(buf, argOff+offFormatFmt), u32At(buf, argOff+offFormatFmt+4); w != 1280 || h != 720 {
		t.Fatalf("default G_FMT = %dx%d, want 1280x720", w, h)
	}

	// ENUM_FRAMEINTERVALS for 1280x720 -> 1/60 at idx 0, 1/30 at idx 1.
	clear(buf[argOff : argOff+sizeFrmIvalEnum])
	put32(buf, argOff+4, pixFmtNV12)
	put32(buf, argOff+8, 1280)
	put32(buf, argOff+12, 720)
	if err := c.ioctlEnumFrameIntervals(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("ENUM_FRAMEINTERVALS: %v", err)
	}
	if u32At(buf, argOff+offFrmIvalU) != 1 || u32At(buf, argOff+offFrmIvalU+4) != 60 {
		t.Fatalf("interval[0] = %d/%d, want 1/60", u32At(buf, argOff+offFrmIvalU), u32At(buf, argOff+offFrmIvalU+4))
	}

	// REQBUFS(2) before STREAMON -> still zero new host connections.
	clear(buf[argOff : argOff+sizeRequestBuffers])
	put32(buf, argOff, 2)
	put32(buf, argOff+4, v4l2BufTypeVideoCapture)
	put32(buf, argOff+8, v4l2MemoryMmap)
	if err := c.ioctlReqBufs(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("REQBUFS: %v", err)
	}
	if srv.conns.Load() != connsAfterProbe {
		t.Fatalf("camera opened host early before STREAMON: conns=%d want %d", srv.conns.Load(), connsAfterProbe)
	}

	// Pre-STREAMON EXPBUF sets hasExportedBuf + mutable slot reference without CPU mmap -> STREAMON picks HW_AHB!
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

	put32(buf, argOff, v4l2BufTypeVideoCapture)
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

	// Lease on pre-STREAMON exported cameraDmaBufFD works through AhbBroker!
	lease, err := camBuf.EnsureLeasedToPeer("codec:/run/video", func(int, int) (uint64, error) { return 301, nil })
	if err != nil {
		t.Fatalf("EnsureLeasedToPeer: %v", err)
	}
	if lease.PeerChannelID != 301 || lease.PoolID != 41 || lease.BufID != 42 || lease.Generation != 43 {
		t.Fatalf("unexpected camera lease: %+v", lease)
	}

	// STREAMOFF immediately sends CAM_CMD_STOP_STREAM (0 ms stop).
	put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOff(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("STREAMOFF: %v", err)
	}
	if srv.stopped.Load() != 1 {
		t.Fatalf("stopped count = %d, want 1", srv.stopped.Load())
	}

	// Mixed mmap + EXPBUF must route to CPU_MEMFD and expose CPUMemfdBacking on exported dma-buf.
	c.hasExportedBuf = true
	c.hasCPUMmap = true
	put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOn(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("STREAMON CPU_MEMFD: %v", err)
	}
	srv.mu.Lock()
	if srv.startMode != camStreamModeCPUMemfd || srv.registeredCnt != 2 {
		t.Fatalf("CPU_MEMFD mode=%d regCnt=%d, want CPU_MEMFD/2", srv.startMode, srv.registeredCnt)
	}
	srv.mu.Unlock()
	if fd, sz, ok := camBuf.CPUMemfdBacking(); !ok || fd < 0 || sz == 0 {
		t.Fatalf("CPUMemfdBacking in CPU_MEMFD mode = (%d, %d, %v), want valid memfd", fd, sz, ok)
	}
}

func TestCameraPermissionDeniedAndAsyncError(t *testing.T) {
	sock := filepath.Join(t.TempDir(), "camera-eacces")
	srv := startMockCameraServer(t, sock)
	srv.startErr = -int32(unix.EACCES)

	info := CameraInfo{
		CameraIndex:        0,
		Name:               "Denied Camera",
		SupportsHWZeroCopy: true,
		Sizes:              []CameraSize{{Width: 640, Height: 480, MaxFPS: 30}},
	}
	dev := NewCameraDevice(sock, 0, info, nil, nil)
	c := newTestCameraFD(dev)
	defer c.Release(context.Background())

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	ctx := context.Background()
	const argOff = 64

	clear(buf[argOff : argOff+sizeRequestBuffers])
	put32(buf, argOff, 2)
	put32(buf, argOff+4, v4l2BufTypeVideoCapture)
	put32(buf, argOff+8, v4l2MemoryMmap)
	if err := c.ioctlReqBufs(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("REQBUFS: %v", err)
	}
	put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOn(ctx, mem, hostarch.Addr(argOff)); !errors.Is(err, unix.EACCES) {
		t.Fatalf("STREAMON denied err=%v, want EACCES", err)
	}
	if c.Readiness(waiter.EventErr)&waiter.EventErr == 0 {
		t.Fatalf("expected POLLERR readiness after EACCES")
	}

	// Async CAM_EVT_ERROR(-EACCES) after stream start must also wake EventErr.
	srv.mu.Lock()
	srv.startErr = 0
	srv.sendAsyncErr = -int32(unix.EACCES)
	srv.mu.Unlock()
	put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOn(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("STREAMON async err test: %v", err)
	}
	w, ch := waiter.NewChannelEntry(waiter.EventErr)
	c.EventRegister(&w)
	<-ch
	c.EventUnregister(&w)
	if !errors.Is(c.fatalErr, unix.EACCES) {
		t.Fatalf("async fatalErr=%v, want EACCES", c.fatalErr)
	}
}
