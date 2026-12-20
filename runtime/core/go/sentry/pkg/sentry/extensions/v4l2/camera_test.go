//go:build linux || android

package v4l2

import (
	"bufio"
	stdcontext "context"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/dbusmock"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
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

	// Lease on pre-STREAMON exported cameraDmaBufFD works through AhbBroker.
	lease, err := camBuf.EnsureLeasedToPeer("codec:/run/video", func(int, int) (uint64, error) { return 301, nil })
	if err != nil {
		t.Fatalf("EnsureLeasedToPeer: %v", err)
	}
	if lease.PeerChannelID != 301 || lease.PoolID != 41 || lease.BufID != 42 || lease.Generation != 43 {
		t.Fatalf("unexpected camera lease: %+v", lease)
	}

	// STREAMOFF immediately sends StopStream (0 ms stop).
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
	sock := filepath.Join(dbusmock.ShortTempDir(t), "camera-eacces")
	srv := startMockCameraServer(t, sock)
	srv.startErr = unix.EACCES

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
	put32(buf, argOff, v4l2BufTypeVideoCapture)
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

func findCameraInteropServerBinary() string {
	const rel = "_main/runtime/camera/rust/camera_interop_server"
	for _, env := range []string{"TEST_SRCDIR", "RUNFILES_DIR"} {
		if base := os.Getenv(env); base != "" {
			cand := filepath.Join(base, rel)
			if _, err := os.Stat(cand); err == nil {
				return cand
			}
		}
	}
	return ""
}

func TestRustCameraInteropEndToEnd(t *testing.T) {
	bin := findCameraInteropServerBinary()
	if bin == "" {
		t.Skip("camera_interop_server runfile not available on this target")
	}
	sock := filepath.Join(dbusmock.ShortTempDir(t), "rust-cam.sock")
	cmd := exec.Command(bin, sock)
	cmd.Stderr = os.Stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatalf("stdin: %v", err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatalf("stdout: %v", err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatalf("start camera_interop_server: %v", err)
	}
	ready := make(chan string, 1)
	go func() {
		sc := bufio.NewScanner(stdout)
		if sc.Scan() {
			ready <- sc.Text()
		}
		close(ready)
	}()
	t.Cleanup(func() {
		_, _ = io.WriteString(stdin, "QUIT\n")
		_ = stdin.Close()
		_ = cmd.Wait()
	})
	select {
	case line, ok := <-ready:
		if !ok || strings.TrimSpace(line) != "READY" {
			t.Fatalf("unexpected banner: %q (ok=%v)", line, ok)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for camera_interop_server READY")
	}

	infos, err := ProbeCameras(stdcontext.Background(), sock, nil)
	if err != nil || len(infos) != 1 || infos[0].Name != "Interop Back Camera" || len(infos[0].Sizes) != 2 {
		t.Fatalf("Rust ProbeCameras = (%+v, %v)", infos, err)
	}

	dev := NewCameraDevice(sock, 0, infos[0], nil, nil)
	c := newTestCameraFD(dev)
	defer c.Release(context.Background())
	// Match interop server's 640x480 pushed frame.
	c.width, c.height = 640, 480
	c.bpl = defaultBytesPerLine(pixFmtNV12, 640)
	c.sizeImage = calcFrameSize(pixFmtNV12, 640, 480)

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	ctx := context.Background()
	const argOff = 64

	clear(buf[argOff : argOff+sizeRequestBuffers])
	put32(buf, argOff, 1)
	put32(buf, argOff+4, v4l2BufTypeVideoCapture)
	put32(buf, argOff+8, v4l2MemoryMmap)
	if err := c.ioctlReqBufs(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("REQBUFS: %v", err)
	}
	put32(buf, argOff, v4l2BufTypeVideoCapture)
	if err := c.ioctlStreamOn(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("STREAMON: %v", err)
	}
	clear(buf[argOff : argOff+sizeBuffer])
	put32(buf, argOff+4, v4l2BufTypeVideoCapture)
	put32(buf, argOff+offBufMemory, v4l2MemoryMmap)
	if err := c.ioctlQBuf(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("QBUF: %v", err)
	}

	w, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	c.EventRegister(&w)
	_, _ = io.WriteString(stdin, "PUSH_CPU_FRAME\n")
	select {
	case <-ch:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for Rust FrameReady signal")
	}
	c.EventUnregister(&w)

	c.mu.Lock()
	gotDone := len(c.doneSlots) == 1 && c.slots[0].bytesUsed == 640*480*3/2 && c.slots[0].timestampNs == 987_654_321
	c.mu.Unlock()
	if !gotDone {
		t.Fatalf("unexpected Rust CPU frame metadata: done=%v slot=%+v", c.doneSlots, c.slots[0])
	}

	ew, ech := waiter.NewChannelEntry(waiter.EventErr)
	c.EventRegister(&ew)
	_, _ = io.WriteString(stdin, "PUSH_EACCES\n")
	select {
	case <-ech:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for Rust StreamError signal")
	}
	c.EventUnregister(&ew)
	if !linuxerr.Equals(linuxerr.EACCES, c.fatalErr) {
		t.Fatalf("Rust async fatalErr = %v, want EACCES", c.fatalErr)
	}
}
