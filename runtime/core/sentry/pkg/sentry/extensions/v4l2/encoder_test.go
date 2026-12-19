//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"path/filepath"
	"sync"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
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
	lastLocalHandle uint32
	lastPeerChan    uint64
	lastPoolID      uint64
	lastBufID       uint64
	lastGen         uint64
	lastInputFDs    int
	attachProdCalls int
	drained         bool
}

func startMockEncoderServer(t *testing.T, sockPath string) *mockEncoderServer {
	t.Helper()
	s := &mockEncoderServer{}
	startTestSeqpacketServer(t, sockPath, s.serveConn)
	return s
}

func (s *mockEncoderServer) serveConn(fd int) {
	buf := make([]byte, 4096)
	for {
		n, fds, err := recvTestSeqpacket(fd, buf)
		if err != nil || n < videoMsgHdrSize {
			hostdev.CloseFDs(fds)
			return
		}
		op := u32At(buf, videoOffOpcode)
		seq := u32At(buf, videoOffSeq)
		switch op {
		case videoEncCmdQueryCaps:
			hostdev.CloseFDs(fds)
			replyMockEncCaps(fd, seq)
		case videoCmdAttachAhbProducer:
			hostdev.CloseFDs(fds)
			s.mu.Lock()
			s.attachProdCalls++
			id := uint64(500 + s.attachProdCalls)
			s.mu.Unlock()
			var resp [videoRespPeerIDSize]byte
			put32(resp[:], videoOffOpcode, videoRespPeerID)
			put32(resp[:], videoOffSeq, seq)
			put64(resp[:], videoRespPeerIDOffPeerID, id)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case videoEncCmdSetParams:
			hostdev.CloseFDs(fds)
			s.mu.Lock()
			s.setParamsCalls = append(s.setParamsCalls, u32At(buf, videoEncSetParamsOffMask))
			if u32At(buf, videoEncSetParamsOffMask)&encParamBitrate != 0 {
				s.lastBitrate = u32At(buf, videoEncSetParamsOffBitrate)
			}
			if u32At(buf, videoEncSetParamsOffMask)&encParamFPS != 0 {
				s.lastFPSNum = u32At(buf, videoEncSetParamsOffFPSNum)
				s.lastFPSDen = u32At(buf, videoEncSetParamsOffFPSDen)
			}
			s.mu.Unlock()
			sendEncOK(fd, seq)
		case videoEncCmdQueueInput:
			s.mu.Lock()
			s.lastInputKind = u32At(buf, videoEncQueueInOffInputKind)
			s.lastLocalHandle = u32At(buf, videoEncQueueInOffLocalFrame)
			s.lastPeerChan = u64At(buf, videoEncQueueInOffPeerChannelID)
			s.lastPoolID = u64At(buf, videoEncQueueInOffPoolID)
			s.lastBufID = u64At(buf, videoEncQueueInOffBufID)
			s.lastGen = u64At(buf, videoEncQueueInOffGeneration)
			s.lastInputFDs = len(fds)
			s.mu.Unlock()
			hostdev.CloseFDs(fds)
			var done [videoEncEvtInputDoneSize]byte
			put32(done[:], videoOffOpcode, videoEncEvtInputDone)
			put32(done[:], videoEncEvtInDoneOffBufIndex, u32At(buf, videoEncQueueInOffBufIndex))
			put32(done[:], videoEncEvtInDoneOffHasFence, 1)
			efd, eErr := unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
			if eErr == nil {
				_ = unix.Sendmsg(fd, done[:], unix.UnixRights(efd), nil, 0)
				_ = unix.Close(efd)
			} else {
				put32(done[:], videoEncEvtInDoneOffHasFence, 0)
				_ = unix.Sendmsg(fd, done[:], nil, nil, 0)
			}
		case videoEncCmdDrain:
			hostdev.CloseFDs(fds)
			s.mu.Lock()
			s.drained = true
			s.mu.Unlock()
			sendEncOK(fd, seq)
			var eos [videoMsgHdrSize]byte
			put32(eos[:], videoOffOpcode, videoEvtEOS)
			_ = unix.Sendmsg(fd, eos[:], nil, nil, 0)
		case videoEncCmdCreate, videoEncCmdRegisterOutputSlot, videoEncCmdRegisterCaptureSlot, videoEncCmdFlush, videoEncCmdDestroy:
			hostdev.CloseFDs(fds)
			sendEncOK(fd, seq)
		default:
			hostdev.CloseFDs(fds)
		}
	}
}

func replyMockEncCaps(fd int, seq uint32) {
	// Emit H264 + AV1 (encoder must expose H264 and filter AV1 out).
	var resp [videoRespCapsHdrSize + 2*videoEncCapSize]byte
	put32(resp[:], videoOffOpcode, videoRespEncCaps)
	put32(resp[:], videoOffSeq, seq)
	put32(resp[:], videoRespCapsOffCount, 2)
	off0 := videoRespCapsHdrSize
	put32(resp[:], off0+videoEncCapOffCodecID, codecH264)
	put32(resp[:], off0+videoEncCapOffMinWidth, 176)
	put32(resp[:], off0+videoEncCapOffMinHeight, 144)
	put32(resp[:], off0+videoEncCapOffMaxWidth, 3840)
	put32(resp[:], off0+videoEncCapOffMaxHeight, 2160)
	put32(resp[:], off0+videoEncCapOffWidthAlign, 16)
	put32(resp[:], off0+videoEncCapOffHeightAlign, 16)
	put32(resp[:], off0+videoEncCapOffMaxBitrate, 20_000_000)
	put32(resp[:], off0+videoEncCapOffMaxFPS, 60)
	put32(resp[:], off0+videoEncCapOffFlags, encCapFlagVBR|encCapFlagCBR)
	off1 := videoRespCapsHdrSize + videoEncCapSize
	put32(resp[:], off1+videoEncCapOffCodecID, codecAV1)
	_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
}

func sendEncOK(fd int, seq uint32) {
	var resp [videoRespOKSize]byte
	put32(resp[:], videoOffOpcode, videoRespOK)
	put32(resp[:], videoOffSeq, seq)
	_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
}

func TestEncoderAlignmentControlsAndStreamParm(t *testing.T) {
	sock := filepath.Join(t.TempDir(), "video-enc")
	srv := startMockEncoderServer(t, sock)
	broker := hostdev.NewAhbBroker()
	dev := NewEncoderDevice(sock, nil, broker)

	e := newEncoderFD(dev)
	client, err := dialCodecClient(stdcontext.Background(), sock, nil, broker, nil, e)
	if err != nil {
		t.Fatalf("dialCodecClient: %v", err)
	}
	defer client.close()
	rawCaps, err := client.queryEncCaps()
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

	// S_FMT OUTPUT_MPLANE with unaligned 1919x1079 -> aligns up to 16-pixel multiples (1920x1088).
	clear(buf[argOff : argOff+sizeFormat])
	put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	put32(buf, argOff+offFormatFmt+0, 1919)
	put32(buf, argOff+offFormatFmt+4, 1079)
	put32(buf, argOff+offFormatFmt+8, pixFmtNV12M)
	if err := e.ioctlSetOrTryFmt(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("S_FMT OUTPUT_MPLANE: %v", err)
	}
	if w, h := u32At(buf, argOff+offFormatFmt+0), u32At(buf, argOff+offFormatFmt+4); w != 1920 || h != 1088 {
		t.Fatalf("aligned dims = %dx%d, want 1920x1088", w, h)
	}
	if planes := buf[argOff+offFormatFmt+offMplaneNumPlanes]; planes != 2 {
		t.Fatalf("NV12M num_planes = %d, want 2", planes)
	}

	// MIN_BUFFERS_FOR_OUTPUT == 2 and B_FRAMES max == 0.
	clear(buf[argOff : argOff+sizeControl])
	put32(buf, argOff, v4l2CIDMinBuffersForOutput)
	if err := e.ioctlGCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil || u32At(buf, argOff+4) != 2 {
		t.Fatalf("MIN_BUFFERS_FOR_OUTPUT = %d err=%v, want 2", u32At(buf, argOff+4), err)
	}
	clear(buf[argOff : argOff+sizeControl])
	put32(buf, argOff, v4l2CIDMpegVideoBFrames)
	put32(buf, argOff+4, 1)
	if err := e.ioctlSCtrl(ctx, mem, hostarch.Addr(argOff)); !linuxerr.Equals(linuxerr.ERANGE, err) {
		t.Fatalf("S_CTRL B_FRAMES=1 err=%v, want ERANGE", err)
	}

	// QUERY_EXT_CTRL + QUERYMENU on BITRATE_MODE.
	clear(buf[argOff : argOff+sizeQueryExtCtrl])
	put32(buf, argOff, v4l2CIDMpegVideoBitrateMode)
	if err := e.ioctlQueryExtCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("QUERY_EXT_CTRL: %v", err)
	}
	if typ := u32At(buf, argOff+4); typ != v4l2CtrlTypeMenu {
		t.Fatalf("BITRATE_MODE type = %d, want MENU", typ)
	}
	clear(buf[argOff : argOff+sizeQueryMenu])
	put32(buf, argOff, v4l2CIDMpegVideoBitrateMode)
	put32(buf, argOff+4, encBitrateModeCBR)
	if err := e.ioctlQueryMenu(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("QUERYMENU CBR: %v", err)
	}

	// Mark encoderCreated so dynamic S_CTRL (bitrate, force KF) and S_PARM hit host SET_PARAMS.
	assertEncoderDynamicParamsAndDrain(t, ctx, srv, e, mem, argOff)
}

func assertEncoderDynamicParamsAndDrain(t *testing.T, ctx context.Context, srv *mockEncoderServer, e *encoderFD, mem *usermem.BytesIO, argOff int) {
	t.Helper()
	buf := mem.Bytes
	e.encoderCreated = true
	clear(buf[argOff : argOff+sizeControl])
	put32(buf, argOff, v4l2CIDMpegVideoBitrate)
	put32(buf, argOff+4, 8_000_000)
	if err := e.ioctlSCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("S_CTRL BITRATE: %v", err)
	}
	clear(buf[argOff : argOff+sizeControl])
	put32(buf, argOff, v4l2CIDMpegVideoForceKeyFrame)
	if err := e.ioctlSCtrl(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("S_CTRL FORCE_KEY_FRAME: %v", err)
	}

	// S_PARM sets timeperframe=1/60 -> wire FPS=60/1.
	clear(buf[argOff : argOff+sizeStreamParm])
	put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	put32(buf, argOff+12, 1)
	put32(buf, argOff+16, 60)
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
	put32(buf, argOff, v4l2EventEOS)
	if err := e.ioctlSubscribeEvent(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("SUBSCRIBE_EVENT EOS: %v", err)
	}
	clear(buf[argOff : argOff+sizeEncoderCmd])
	put32(buf, argOff, v4l2EncCmdStop)
	if err := e.ioctlEncoderCmd(ctx, mem, hostarch.Addr(argOff), true); err != nil {
		t.Fatalf("ENCODER_CMD(STOP): %v", err)
	}
	waitEntry, waitCh := waiter.NewChannelEntry(waiter.EventPri)
	e.EventRegister(&waitEntry)
	<-waitCh
	e.EventUnregister(&waitEntry)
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
func (g *stubGpuExportDmaBuf) ProducerKey() string                             { return "display:/tmp/kms" }
func (g *stubGpuExportDmaBuf) CPUMemfdBacking() (int, uint64, bool) {
	if g.cpuFD >= 0 {
		return g.cpuFD, g.cpuSize, true
	}
	return -1, 0, false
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
	sock := filepath.Join(t.TempDir(), "video-enc-dmabuf")
	srv := startMockEncoderServer(t, sock)
	broker := hostdev.NewAhbBroker()
	dev := NewEncoderDevice(sock, nil, broker)

	e := newEncoderFD(dev)
	e.outSlots = []*encOutputSlot{{index: 0, memory: v4l2MemoryDmaBuf, queued: true}}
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
	waitEntry, ch := waiter.NewChannelEntry(waiter.WritableEvents)
	e.EventRegister(&waitEntry)
	<-ch
	e.EventUnregister(&waitEntry)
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
	waitEntryGPU, chGPU := waiter.NewChannelEntry(waiter.WritableEvents)
	e.EventRegister(&waitEntryGPU)
	<-chGPU
	e.EventUnregister(&waitEntryGPU)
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
	waitEntry2, ch2 := waiter.NewChannelEntry(waiter.WritableEvents)
	e.EventRegister(&waitEntry2)
	<-ch2
	e.EventUnregister(&waitEntry2)
	srv.mu.Lock()
	if srv.lastInputKind != encInputKindMemfd || srv.lastInputFDs != 1 {
		t.Fatalf("dumb memfd wire: kind=%d fds=%d, want MEMFD/1", srv.lastInputKind, srv.lastInputFDs)
	}
	srv.mu.Unlock()
}
