//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"path/filepath"
	"sync"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/dbusmock"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

type mockEncoderServer struct {
	mu              sync.Mutex
	setParamsCalls  []uint32
	lastBitrate     uint32
	lastFPSNum      uint32
	lastFPSDen      uint32
	lastInputKind   uint32
	lastInputLength uint32
	lastDataOffset  uint32
	lastLocalHandle uint32
	lastPeerChan    uint64
	lastPoolID      uint64
	lastBufID       uint64
	lastGen         uint64
	lastInputFDs    int
	lastCreateColor [3]uint32
	attachProdCalls int
	drained         bool
}

func startMockEncoderServer(t *testing.T, sockPath string) *mockEncoderServer {
	t.Helper()
	s := &mockEncoderServer{}
	dbusmock.Start(t, sockPath, s.handleDbus)
	return s
}

func (s *mockEncoderServer) handleDbus(conn *dbusmock.Conn, _, member string, body []any) ([]any, *dbus.Error) {
	switch member {
	case "EncQueryCaps":
		// Emit H264 + AV1 (encoder must expose H264 and filter AV1 out).
		return []any{[]mockEncCapWire{
			{
				CodecID:     codecH264,
				MaxWidth:    3840,
				MaxHeight:   2160,
				MinWidth:    176,
				MinHeight:   144,
				WidthAlign:  16,
				HeightAlign: 16,
				MaxBitrate:  20_000_000,
				MaxFPS:      60,
				Flags:       encCapFlagVBR | encCapFlagCBR,
			},
			{CodecID: codecAV1},
		}}, nil
	case "AttachAhbProducer":
		s.mu.Lock()
		s.attachProdCalls++
		id := uint64(500 + s.attachProdCalls)
		s.mu.Unlock()
		return []any{id}, nil
	case "EncSetParams":
		mask, _ := body[0].(uint32)
		bitrate, _ := body[1].(uint32)
		fpsNum, _ := body[3].(uint32)
		fpsDen, _ := body[4].(uint32)
		s.mu.Lock()
		s.setParamsCalls = append(s.setParamsCalls, mask)
		if mask&encParamBitrate != 0 {
			s.lastBitrate = bitrate
		}
		if mask&encParamFPS != 0 {
			s.lastFPSNum = fpsNum
			s.lastFPSDen = fpsDen
		}
		s.mu.Unlock()
		return nil, nil
	case "EncQueueInput":
		bufIdx, _ := body[0].(uint32)
		fds, _ := body[15].([]dbus.UnixFD)
		s.mu.Lock()
		s.lastInputKind, _ = body[1].(uint32)
		s.lastInputLength, _ = body[2].(uint32)
		s.lastLocalHandle, _ = body[9].(uint32)
		s.lastPeerChan, _ = body[10].(uint64)
		s.lastPoolID, _ = body[11].(uint64)
		s.lastBufID, _ = body[12].(uint64)
		s.lastGen, _ = body[13].(uint64)
		s.lastDataOffset, _ = body[14].(uint32)
		s.lastInputFDs = len(fds)
		s.mu.Unlock()
		go func() {
			efd, eErr := unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
			if eErr == nil {
				defer func() { _ = unix.Close(efd) }()
				_ = conn.Emit(codecObjectPath, InterfaceCodec1, "EncInputDone", bufIdx, int32(0), []dbus.UnixFD{dbus.UnixFD(efd)})
			} else {
				_ = conn.Emit(codecObjectPath, InterfaceCodec1, "EncInputDone", bufIdx, int32(0), []dbus.UnixFD{})
			}
		}()
		return nil, nil
	case "EncDrain":
		s.mu.Lock()
		s.drained = true
		s.mu.Unlock()
		go func() {
			_ = conn.Emit(codecObjectPath, InterfaceCodec1, "Eos")
		}()
		return nil, nil
	case "EncCreate":
		if len(body) >= 5 {
			if col, ok := body[4].([]any); ok && len(col) == 3 {
				s.mu.Lock()
				s.lastCreateColor[0], _ = col[0].(uint32)
				s.lastCreateColor[1], _ = col[1].(uint32)
				s.lastCreateColor[2], _ = col[2].(uint32)
				s.mu.Unlock()
			}
		}
		return nil, nil
	case "EncRegisterOutputSlot", "EncRegisterCaptureSlot", "EncFlush", "EncDestroy", "EncQueueCapture":
		return nil, nil
	default:
		return nil, dbusmock.ErrnoError(unix.ENOSYS, "unknown "+member)
	}
}

func waitForEncoderEvent(e *encoderFD, mask waiter.EventMask) {
	waitEntry, ch := waiter.NewChannelEntry(mask)
	e.EventRegister(&waitEntry)
	defer e.EventUnregister(&waitEntry)
	if e.Readiness(mask)&mask != 0 {
		return
	}
	<-ch
}

func TestEncoderAlignmentControlsAndStreamParm(t *testing.T) {
	sock := filepath.Join(dbusmock.ShortTempDir(t), "video-enc")
	srv := startMockEncoderServer(t, sock)
	broker := hostdev.NewAhbBroker()
	dev := NewEncoderDevice(sock, nil, broker)

	e := newEncoderFD(dev)
	client, err := dialCodecClient(stdcontext.Background(), sock, nil, broker, nil, e)
	if err != nil {
		t.Fatalf("dialCodecClient: %v", err)
	}
	defer client.close()
	rawCaps, err := client.queryEncCaps(stdcontext.Background())
	if err != nil {
		t.Fatalf("queryEncCaps: %v", err)
	}
	e.client = client
	e.caps = filterSupportedEncCaps(rawCaps)
	if len(e.caps) != 1 || e.caps[0].codecID != codecH264 {
		t.Fatalf("filtered caps = %+v, want only H264 (AV1 stripped)", e.caps)
	}
	e.initFromCap(e.caps[0])

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	ctx := context.Background()
	const argOff = 64

	// S_FMT OUTPUT_MPLANE with unaligned 1919x1079 -> aligns up to 16-pixel multiples (1920x1088)
	// and negotiates single-plane NV12 (num_planes=1) for 1-FD dma-buf import interoperability.
	clear(buf[argOff : argOff+sizeFormat])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	hostdev.Put32(buf, argOff+offFormatFmt+0, 1919)
	hostdev.Put32(buf, argOff+offFormatFmt+4, 1079)
	hostdev.Put32(buf, argOff+offFormatFmt+8, 0x32314d4e) // unsupported 'NM12' negotiates to 'NV12'
	if err := e.ioctlSetOrTryFmt(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("S_FMT OUTPUT_MPLANE: %v", err)
	}
	if w, h := hostdev.U32At(buf, argOff+offFormatFmt+0), hostdev.U32At(buf, argOff+offFormatFmt+4); w != 1920 || h != 1088 {
		t.Fatalf("aligned dims = %dx%d, want 1920x1088", w, h)
	}
	if got := hostdev.U32At(buf, argOff+offFormatFmt+8); got != pixFmtNV12 {
		t.Fatalf("negotiated fourcc = %#x, want NV12 (%#x)", got, pixFmtNV12)
	}
	if planes := buf[argOff+offFormatFmt+offMplaneNumPlanes]; planes != 1 {
		t.Fatalf("NV12 num_planes = %d, want 1", planes)
	}

	// MIN_BUFFERS_FOR_CAPTURE == 16, MIN_BUFFERS_FOR_OUTPUT == 2, and B_FRAMES max == 0.
	clear(buf[argOff : argOff+sizeControl])
	hostdev.Put32(buf, argOff, v4l2CIDMinBuffersForCapture)
	if err := e.ioctlGCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil || hostdev.U32At(buf, argOff+4) != encMinCaptureBufs {
		t.Fatalf("MIN_BUFFERS_FOR_CAPTURE = %d err=%v, want %d", hostdev.U32At(buf, argOff+4), err, encMinCaptureBufs)
	}
	clear(buf[argOff : argOff+sizeControl])
	hostdev.Put32(buf, argOff, v4l2CIDMinBuffersForOutput)
	if err := e.ioctlGCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil || hostdev.U32At(buf, argOff+4) != 2 {
		t.Fatalf("MIN_BUFFERS_FOR_OUTPUT = %d err=%v, want 2", hostdev.U32At(buf, argOff+4), err)
	}
	clear(buf[argOff : argOff+sizeControl])
	hostdev.Put32(buf, argOff, v4l2CIDMpegVideoBFrames)
	hostdev.Put32(buf, argOff+4, 1)
	if err := e.ioctlSCtrl(ctx, mem, hostarch.Addr(argOff)); !linuxerr.Equals(linuxerr.ERANGE, err) {
		t.Fatalf("S_CTRL B_FRAMES=1 err=%v, want ERANGE", err)
	}

	// QUERY_EXT_CTRL + QUERYMENU on BITRATE_MODE.
	clear(buf[argOff : argOff+sizeQueryExtCtrl])
	hostdev.Put32(buf, argOff, v4l2CIDMpegVideoBitrateMode)
	if err := e.ioctlQueryExtCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("QUERY_EXT_CTRL: %v", err)
	}
	if typ := hostdev.U32At(buf, argOff+4); typ != v4l2CtrlTypeMenu {
		t.Fatalf("BITRATE_MODE type = %d, want MENU", typ)
	}
	clear(buf[argOff : argOff+sizeQueryMenu])
	hostdev.Put32(buf, argOff, v4l2CIDMpegVideoBitrateMode)
	hostdev.Put32(buf, argOff+4, encBitrateModeCBR)
	if err := e.ioctlQueryMenu(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("QUERYMENU CBR: %v", err)
	}

	// Mark sessionCreated so dynamic S_CTRL (bitrate, force KF) and S_PARM hit host SET_PARAMS.
	assertEncoderDynamicParamsAndDrain(t, ctx, srv, e, mem, argOff)
}

func assertEncoderDynamicParamsAndDrain(t *testing.T, ctx context.Context, srv *mockEncoderServer, e *encoderFD, mem *usermem.BytesIO, argOff int) {
	t.Helper()
	buf := mem.Bytes
	e.sessionCreated = true
	clear(buf[argOff : argOff+sizeControl])
	hostdev.Put32(buf, argOff, v4l2CIDMpegVideoBitrate)
	hostdev.Put32(buf, argOff+4, 8_000_000)
	if err := e.ioctlSCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("S_CTRL BITRATE: %v", err)
	}
	clear(buf[argOff : argOff+sizeControl])
	hostdev.Put32(buf, argOff, v4l2CIDMpegVideoForceKeyFrame)
	if err := e.ioctlSCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("S_CTRL FORCE_KEY_FRAME: %v", err)
	}

	// S_PARM sets timeperframe=1/60 -> wire FPS=60/1.
	clear(buf[argOff : argOff+sizeStreamParm])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	hostdev.Put32(buf, argOff+12, 1)
	hostdev.Put32(buf, argOff+16, 60)
	if err := e.ioctlSParm(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("S_PARM: %v", err)
	}
	srv.mu.Lock()
	gotBR, gotFPSNum, gotFPSDen := srv.lastBitrate, srv.lastFPSNum, srv.lastFPSDen
	srv.mu.Unlock()
	if gotBR != 8_000_000 || gotFPSNum != 60 || gotFPSDen != 1 {
		t.Fatalf("SET_PARAMS got bitrate=%d fps=%d/%d, want 8000000 60/1", gotBR, gotFPSNum, gotFPSDen)
	}

	// ENCODER_CMD(STOP) triggers host DRAIN and EOS readiness.
	clear(buf[argOff : argOff+sizeEventSubscription])
	hostdev.Put32(buf, argOff, v4l2EventEOS)
	if err := e.ioctlSubscribeEvent(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("SUBSCRIBE_EVENT EOS: %v", err)
	}
	clear(buf[argOff : argOff+sizeEncoderCmd])
	hostdev.Put32(buf, argOff, v4l2CodecCmdStop)
	if err := e.ioctlEncoderCmd(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("ENCODER_CMD(STOP): %v", err)
	}
	waitForEncoderEvent(e, waiter.EventPri)
	if !e.eosReached {
		t.Fatalf("expected eosReached after ENCODER_CMD(STOP)")
	}
}

type stubGpuExportDmaBuf struct {
	vfs.FileDescriptionDefaultImpl
	vfs.NoLockFD

	cpuFD           int
	cpuSize         uint64
	importedFenceFD int
	exportedPeerID  uint64
}

func (*stubGpuExportDmaBuf) Release(context.Context) {}
func (*stubGpuExportDmaBuf) Stat(context.Context, vfs.StatOptions) (linux.Statx, error) {
	return linux.Statx{}, nil
}
func (*stubGpuExportDmaBuf) SetStat(context.Context, vfs.SetStatOptions) error { return nil }
func (g *stubGpuExportDmaBuf) ProducerKey() string                             { return "graphics:/tmp/kms" }
func (g *stubGpuExportDmaBuf) CPUMemfdBacking() (int, uint64, func(), bool) {
	if g.cpuFD >= 0 {
		return g.cpuFD, g.cpuSize, nil, true
	}
	return -1, 0, nil, false
}
func (*stubGpuExportDmaBuf) SnapshotImplicitWriteFenceFD() (int, error) {
	return unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
}
func (g *stubGpuExportDmaBuf) ImportReadReleaseFenceFD(fd int) error {
	g.importedFenceFD = fd
	return unix.Close(fd)
}
func (*stubGpuExportDmaBuf) AttachAhbConsumer(int, int) (uint64, error) { return 77, nil }
func (g *stubGpuExportDmaBuf) ExportToAhbPeer(peerID uint64, _ int) (hostdev.AhbLease, error) {
	g.exportedPeerID = peerID
	return hostdev.AhbLease{PoolID: 9, BufID: 10, Generation: 11, Width: 1280, Height: 720, FourCC: pixFmtABGR32}, nil
}

func TestEncoderDmaBufFourWayDispatch(t *testing.T) {
	sock := filepath.Join(dbusmock.ShortTempDir(t), "video-enc-dmabuf")
	srv := startMockEncoderServer(t, sock)
	broker := hostdev.NewAhbBroker()
	dev := NewEncoderDevice(sock, nil, broker)

	e := newEncoderFD(dev)
	e.outSlots = []*encOutputSlot{{queueSlot: queueSlot{index: 0, queued: true}, memory: v4l2MemoryDmaBuf}}
	client, err := dialCodecClient(stdcontext.Background(), sock, nil, broker, nil, e)
	if err != nil {
		t.Fatalf("dialCodecClient: %v", err)
	}
	defer client.close()
	e.client = client
	e.streamingOutput = true

	// 1. LocalCodecFrameDmaBuf (/dev/video32 -> /dev/video33 0-hop).
	localBuf := &videoDmaBufFD{frameHandle: 0xC000_0042, fenceFD: -1}
	if err := dispatchEncDmaBufInput(client, broker, e.consumerKey(), localBuf, encQueueInputParams{bufIndex: 0}); err != nil {
		t.Fatalf("local dispatch: %v", err)
	}
	waitForEncoderEvent(e, waiter.WritableEvents)
	srv.mu.Lock()
	if srv.lastInputKind != encInputKindLocalFrame || srv.lastLocalHandle != 0xC000_0042 {
		t.Fatalf("local kind=%d handle=%#x", srv.lastInputKind, srv.lastLocalHandle)
	}
	srv.mu.Unlock()

	// 2. GpuExportableDmaBuf (3D ColorBuffer -> AhbBroker + async release fence feedback).
	gpu3D := &stubGpuExportDmaBuf{cpuFD: -1, importedFenceFD: -1}
	e.mu.Lock()
	e.outSlots[0].queued = true
	e.outSlots[0].gpuBuf = gpu3D
	e.doneOutput = nil
	e.mu.Unlock()
	if err := dispatchEncDmaBufInput(client, broker, e.consumerKey(), gpu3D, encQueueInputParams{bufIndex: 0}); err != nil {
		t.Fatalf("gpu 3D dispatch: %v", err)
	}
	waitForEncoderEvent(e, waiter.WritableEvents)
	if gpu3D.exportedPeerID != 77 || gpu3D.importedFenceFD < 0 {
		t.Fatalf("gpu3D peer=%d importedFence=%d want 77 / >=0", gpu3D.exportedPeerID, gpu3D.importedFenceFD)
	}
	srv.mu.Lock()
	if srv.lastInputKind != encInputKindAhbPool || srv.lastPoolID != 9 || srv.lastBufID != 10 || srv.lastGen != 11 || srv.lastPeerChan != 501 {
		t.Fatalf("gpu3D wire: kind=%d chan=%d pool=%d buf=%d gen=%d", srv.lastInputKind, srv.lastPeerChan, srv.lastPoolID, srv.lastBufID, srv.lastGen)
	}
	srv.mu.Unlock()

	// 3. CPUBackingDmaBuf fallback (e.g. camera CPU_MEMFD or dumb buffer).
	backing, err := hostdev.CreateMemfdBacking("test-cpu-dmabuf", 4096)
	if err != nil {
		t.Fatalf("CreateMemfdBacking: %v", err)
	}
	defer func() { _ = backing.Close() }()
	e.mu.Lock()
	e.outSlots[0].queued = true
	e.doneOutput = nil
	e.mu.Unlock()
	gpuDumb := &stubGpuExportDmaBuf{cpuFD: backing.FD(), cpuSize: 4096}
	if err := dispatchEncDmaBufInput(client, broker, e.consumerKey(), gpuDumb, encQueueInputParams{bufIndex: 0}); err != nil {
		t.Fatalf("dumb memfd dispatch: %v", err)
	}
	waitForEncoderEvent(e, waiter.WritableEvents)
	srv.mu.Lock()
	if srv.lastInputKind != encInputKindMemfd || srv.lastInputFDs != 1 {
		t.Fatalf("dumb memfd wire: kind=%d fds=%d, want MEMFD/1", srv.lastInputKind, srv.lastInputFDs)
	}
	srv.mu.Unlock()
}

func TestEncoderQBufOutputBoundsCheck(t *testing.T) {
	dev := NewEncoderDevice("", nil, nil)
	e := newEncoderFD(dev)
	e.outMemory = v4l2MemoryMmap
	e.outSlots = []*encOutputSlot{{
		queueSlot: queueSlot{index: 0, length: 4096},
		memory:    v4l2MemoryMmap,
	}}
	buf := make([]byte, sizeBuffer)
	mem := &usermem.BytesIO{Bytes: make([]byte, 256)}
	e.mu.Lock()
	defer e.mu.Unlock()
	planes := []bufferPlaneData{{bytesUsed: 4097, dataOffset: 0}}
	if err := e.qbufOutputLocked(nil, mem, 0, buf, v4l2BufTypeVideoOutputMplane, v4l2MemoryMmap, 0, planes, 0); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("plane-0 overflow qbufOutputLocked err = %v, want EINVAL", err)
	}
}

func TestEncoderColorspaceRGBA32AndCaptureReqBufsFloor(t *testing.T) {
	sock := filepath.Join(dbusmock.ShortTempDir(t), "video-enc-color")
	srv := startMockEncoderServer(t, sock)
	broker := hostdev.NewAhbBroker()
	dev := NewEncoderDevice(sock, nil, broker)

	e := newEncoderFD(dev)
	client, err := dialCodecClient(stdcontext.Background(), sock, nil, broker, nil, e)
	if err != nil {
		t.Fatalf("dialCodecClient: %v", err)
	}
	defer client.close()
	rawCaps, err := client.queryEncCaps(stdcontext.Background())
	if err != nil {
		t.Fatalf("queryEncCaps: %v", err)
	}
	e.client = client
	e.caps = filterSupportedEncCaps(rawCaps)
	e.initFromCap(e.caps[0])

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	ctx := context.Background()
	const argOff = 64

	// 0. Open-time G_FMT and dimension-less TRY_FMT(0x0) keep V4L2_COLORSPACE_DEFAULT (0), so
	// echoing them into SD S_FMT(640x360) resolves to BT.601 Limited rather than 1080p REC709.
	clear(buf[argOff : argOff+sizeFormat])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	if err := e.ioctlGFmt(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("open-time G_FMT OUTPUT: %v", err)
	}
	if cs := hostdev.U32At(buf, argOff+offFormatFmt+16); cs != v4l2ColorspaceDefault {
		t.Fatalf("open-time G_FMT colorspace = %d, want DEFAULT (%d)", cs, v4l2ColorspaceDefault)
	}
	// Simulate FFmpeg v4l2_try_raw_format: TRY_FMT(w=0, h=0, colorspace=0) -> S_FMT(640x360).
	clear(buf[argOff : argOff+sizeFormat])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	hostdev.Put32(buf, argOff+offFormatFmt+8, pixFmtNV12)
	if err := e.ioctlSetOrTryFmt(ctx, mem, hostarch.Addr(argOff), false); err != nil {
		t.Fatalf("TRY_FMT 0x0 NV12: %v", err)
	}
	if cs := hostdev.U32At(buf, argOff+offFormatFmt+16); cs != v4l2ColorspaceDefault {
		t.Fatalf("TRY_FMT 0x0 colorspace = %d, want DEFAULT (%d)", cs, v4l2ColorspaceDefault)
	}
	hostdev.Put32(buf, argOff+offFormatFmt+0, 640)
	hostdev.Put32(buf, argOff+offFormatFmt+4, 360)
	if err := e.ioctlSetOrTryFmt(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("echoed TRY_FMT -> S_FMT 640x360: %v", err)
	}
	if cs := hostdev.U32At(buf, argOff+offFormatFmt+16); cs != v4l2ColorspaceSMPTE170M {
		t.Fatalf("echoed SD S_FMT colorspace = %d, want SMPTE170M (%d)", cs, v4l2ColorspaceSMPTE170M)
	}

	// 1. S_FMT OUTPUT_MPLANE with explicit BT.601 SMPTE170M + RGBA32 ('AB24').
	clear(buf[argOff : argOff+sizeFormat])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	hostdev.Put32(buf, argOff+offFormatFmt+0, 1920)
	hostdev.Put32(buf, argOff+offFormatFmt+4, 1088)
	hostdev.Put32(buf, argOff+offFormatFmt+8, pixFmtRGBA32)
	hostdev.Put32(buf, argOff+offFormatFmt+16, v4l2ColorspaceSMPTE170M)
	buf[argOff+offFormatFmt+offMplaneYcbcrEnc] = v4l2YcbcrEnc601
	buf[argOff+offFormatFmt+offMplaneQuantization] = v4l2QuantizationLimRange
	buf[argOff+offFormatFmt+offMplaneXferFunc] = v4l2XferFunc709
	if err := e.ioctlSetOrTryFmt(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("S_FMT RGBA32 BT.601: %v", err)
	}
	if got := hostdev.U32At(buf, argOff+offFormatFmt+8); got != pixFmtRGBA32 {
		t.Fatalf("RGBA32 fourcc = %#x, want %#x", got, pixFmtRGBA32)
	}
	if bpl := hostdev.U32At(buf, argOff+offFormatFmt+offMplanePlaneFmt+4); bpl != 1920*4 {
		t.Fatalf("RGBA32 bytesperline = %d, want %d", bpl, 1920*4)
	}
	if cs := hostdev.U32At(buf, argOff+offFormatFmt+16); cs != v4l2ColorspaceSMPTE170M {
		t.Fatalf("S_FMT echoed colorspace = %d, want SMPTE170M (%d)", cs, v4l2ColorspaceSMPTE170M)
	}
	e.mu.Lock()
	err = e.ensureEncoderLocked()
	e.mu.Unlock()
	if err != nil {
		t.Fatalf("ensureEncoderLocked: %v", err)
	}
	srv.mu.Lock()
	gotColor := srv.lastCreateColor
	srv.mu.Unlock()
	if gotColor != [3]uint32{colorStdBT601NTSC, colorXferSDRVideo, colorRangeLimited} {
		t.Fatalf("EncCreate color = %v, want BT601_NTSC/SDR/LIMITED (%v)",
			gotColor, [3]uint32{colorStdBT601NTSC, colorXferSDRVideo, colorRangeLimited})
	}

	// 2. S_FMT OUTPUT_MPLANE with RGBX32 ('XB24') + unspecified colorspace on SD 640x480 -> BT.601 Limited.
	clear(buf[argOff : argOff+sizeFormat])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	hostdev.Put32(buf, argOff+offFormatFmt+0, 640)
	hostdev.Put32(buf, argOff+offFormatFmt+4, 480)
	hostdev.Put32(buf, argOff+offFormatFmt+8, pixFmtRGBX32)
	if err := e.ioctlSetOrTryFmt(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("S_FMT RGBX32 SD: %v", err)
	}
	if got := hostdev.U32At(buf, argOff+offFormatFmt+8); got != pixFmtRGBX32 {
		t.Fatalf("RGBX32 fourcc = %#x, want %#x", got, pixFmtRGBX32)
	}
	if cs := hostdev.U32At(buf, argOff+offFormatFmt+16); cs != v4l2ColorspaceSMPTE170M {
		t.Fatalf("SD default colorspace = %d, want SMPTE170M (%d)", cs, v4l2ColorspaceSMPTE170M)
	}

	// 3. VIDIOC_REQBUFS(CAPTURE, count=4) enforces encMinCaptureBufs (16); count=0 releases slots.
	clear(buf[argOff : argOff+sizeRequestBuffers])
	hostdev.Put32(buf, argOff+0, 4)
	hostdev.Put32(buf, argOff+4, v4l2BufTypeVideoCaptureMplane)
	hostdev.Put32(buf, argOff+8, v4l2MemoryMmap)
	if err := e.ioctlReqBufs(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("REQBUFS CAPTURE 4: %v", err)
	}
	if got := hostdev.U32At(buf, argOff+0); got != encMinCaptureBufs {
		t.Fatalf("REQBUFS CAPTURE count = %d, want %d", got, encMinCaptureBufs)
	}
	clear(buf[argOff : argOff+sizeRequestBuffers])
	hostdev.Put32(buf, argOff+0, 0)
	hostdev.Put32(buf, argOff+4, v4l2BufTypeVideoCaptureMplane)
	hostdev.Put32(buf, argOff+8, v4l2MemoryMmap)
	if err := e.ioctlReqBufs(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("REQBUFS CAPTURE 0: %v", err)
	}
	if got := hostdev.U32At(buf, argOff+0); got != 0 {
		t.Fatalf("REQBUFS CAPTURE 0 count = %d, want 0", got)
	}
}
