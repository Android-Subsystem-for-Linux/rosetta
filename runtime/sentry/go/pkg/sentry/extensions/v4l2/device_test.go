//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"math"
	"path/filepath"
	"strings"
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
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

func TestCalcFrameSizeChecked(t *testing.T) {
	tests := []struct {
		name   string
		fourcc uint32
		stride uint32
		height uint32
		want   uint32
		wantOK bool
	}{
		{name: "nv12_1080p", fourcc: pixFmtNV12, stride: 1920, height: 1080, want: 3110400, wantOK: true},
		{name: "yu12_vga", fourcc: pixFmtYU12, stride: 640, height: 480, want: 460800, wantOK: true},
		{name: "yuyv_vga", fourcc: pixFmtYUYV, stride: 640, height: 480, want: 614400, wantOK: true},
		{name: "abgr32_720p", fourcc: pixFmtABGR32, stride: 1280, height: 720, want: 3686400, wantOK: true},
		{name: "rgba32_1080p", fourcc: pixFmtRGBA32, stride: 1920, height: 1080, want: 8294400, wantOK: true},
		{name: "rgbx32_720p", fourcc: pixFmtRGBX32, stride: 1280, height: 720, want: 3686400, wantOK: true},
		{name: "nv12_odd_both", fourcc: pixFmtNV12, stride: 17, height: 11, want: 295, wantOK: true},
		{name: "nv12_odd_width", fourcc: pixFmtNV12, stride: 19, height: 12, want: 348, wantOK: true},
		{name: "nv12_odd_height", fourcc: pixFmtNV12, stride: 18, height: 13, want: 360, wantOK: true},
		{name: "p010_1080p", fourcc: pixFmtP010, stride: 1920, height: 1080, want: 6220800, wantOK: true},
		{name: "nv12_overflow", fourcc: pixFmtNV12, stride: math.MaxUint32, height: math.MaxUint32, want: 0, wantOK: false},
		{name: "p010_overflow", fourcc: pixFmtP010, stride: math.MaxUint32, height: math.MaxUint32, want: 0, wantOK: false},
		{name: "abgr32_overflow", fourcc: pixFmtABGR32, stride: math.MaxUint32, height: math.MaxUint32, want: 0, wantOK: false},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			got, ok := calcFrameSizeChecked(tc.fourcc, tc.stride, tc.height)
			if ok != tc.wantOK || got != tc.want {
				t.Fatalf("calcFrameSizeChecked(%#x, %d, %d) = (%d, %v), want (%d, %v)",
					tc.fourcc, tc.stride, tc.height, got, ok, tc.want, tc.wantOK)
			}
		})
	}
}

type stubVideoSink struct {
	ready []outputReadyEvent
}

func (*stubVideoSink) onInputDone(uint32, int32)           {}
func (s *stubVideoSink) onOutputReady(ev outputReadyEvent) { s.ready = append(s.ready, ev) }
func (*stubVideoSink) onSourceChange(sourceChangeEvent)    {}
func (*stubVideoSink) onEOS()                              {}
func (*stubVideoSink) onFatalError(error)                  {}

func TestDispatchOutputReadyExtendedAndFenceFDs(t *testing.T) {
	sink := &stubVideoSink{}
	c := &codecClient{decSink: sink}

	// 0-FD event with populated pool/buf/generation fields.
	body := &Codec1OutputReadySignalBody{
		CapIndex:    2,
		FrameHandle: 0xC0000005,
		Dims: struct {
			V0 uint32
			V1 uint32
			V2 uint32
			V3 uint32
			V4 uint32
		}{1280, 720, 1280, 1280, 1280 * 720},
		Crop: struct {
			V0 uint32
			V1 uint32
			V2 uint32
			V3 uint32
		}{0, 0, 1280, 720},
		Color: struct {
			V0 uint32
			V1 uint32
			V2 uint32
		}{0, 0, 0},
		Ahb: struct {
			V0 uint64
			V1 uint64
			V2 uint64
		}{11, 22, 33},
	}
	c.dispatchOutputReady(body)
	if len(sink.ready) != 1 || sink.ready[0].fenceFD != -1 || sink.ready[0].frameHandle != 0xC0000005 ||
		sink.ready[0].poolID != 11 || sink.ready[0].bufID != 22 || sink.ready[0].generation != 33 {
		t.Fatalf("unexpected 0-FD event: %+v", sink.ready)
	}

	// 1-FD event must return the FD marked FD_CLOEXEC.
	efd, err := unix.Eventfd(0, unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("Eventfd: %v", err)
	}
	body.Fence = []dbus.UnixFD{dbus.UnixFD(efd)}
	c.dispatchOutputReady(body)
	if len(sink.ready) != 2 || sink.ready[1].fenceFD != efd {
		_ = unix.Close(efd)
		t.Fatalf("unexpected 1-FD event: %+v", sink.ready)
	}
	flags, fErr := unix.FcntlInt(uintptr(sink.ready[1].fenceFD), unix.F_GETFD, 0)
	if fErr != nil || flags&unix.FD_CLOEXEC == 0 {
		_ = unix.Close(sink.ready[1].fenceFD)
		t.Fatalf("fenceFD missing FD_CLOEXEC: flags=%#x err=%v", flags, fErr)
	}
	if err := unix.Close(sink.ready[1].fenceFD); err != nil {
		t.Fatalf("Close(fenceFD): %v", err)
	}
}

func TestPopulateSysfsMergesMultipleNodesAndUdevEntries(t *testing.T) {
	custom := &sys.CustomSysfs{}
	// First populate camera nodes, then merge decoder + encoder nodes without clobbering.
	camNodes := []SysfsNode{
		{Minor: 0, Name: "video0", Product: "Back Camera", IsCaptureOnly: true},
		{Minor: 1, Name: "video1", Product: "Front Camera", IsCaptureOnly: true},
	}
	codecNodes := []SysfsNode{
		{Minor: DecoderMinor, Name: "video32", Product: decoderCardName},
		{Minor: EncoderMinor, Name: "video33", Product: encoderCardName},
	}
	PopulateSysfs(custom, camNodes)
	PopulateSysfs(custom, codecNodes)

	v4lDirs := custom.Devices["virtual"].Dirs["video4linux"].Dirs
	classLinks := custom.Class["video4linux"].Symlinks
	for _, want := range []struct {
		name  string
		minor string
	}{
		{"video0", "81:0"},
		{"video1", "81:1"},
		{"video32", "81:32"},
		{"video33", "81:33"},
	} {
		if _, ok := v4lDirs[want.name]; !ok {
			t.Fatalf("missing /sys/devices/virtual/video4linux/%s", want.name)
		}
		if _, ok := classLinks[want.name]; !ok {
			t.Fatalf("missing /sys/class/video4linux/%s", want.name)
		}
		if _, ok := custom.DevChar[want.minor]; !ok {
			t.Fatalf("missing /sys/dev/char/%s", want.minor)
		}
	}

	udev := UdevEntries(append(camNodes, codecNodes...))
	if !strings.Contains(udev["c81:0"], "E:ID_V4L_CAPABILITIES=:capture:") {
		t.Fatalf("camera udev entry = %q, want :capture:", udev["c81:0"])
	}
	if !strings.Contains(udev["c81:32"], "E:ID_V4L_CAPABILITIES=:m2m:") ||
		!strings.Contains(udev["c81:33"], "E:ID_V4L_CAPABILITIES=:m2m:") {
		t.Fatalf("codec udev entries = %q / %q, want :m2m:", udev["c81:32"], udev["c81:33"])
	}
}

type mockDecCapWire struct {
	CodecID   uint32
	MaxWidth  uint32
	MaxHeight uint32
	Flags     uint32
}

type mockEncCapWire struct {
	CodecID     uint32
	MaxWidth    uint32
	MaxHeight   uint32
	MinWidth    uint32
	MinHeight   uint32
	WidthAlign  uint32
	HeightAlign uint32
	MaxBitrate  uint32
	MaxFPS      uint32
	Flags       uint32
}

func TestProbeCodecEmptySelfHealAndAV1Filtering(t *testing.T) {
	// 1. Self-heal on ENOENT starts the server on demand; empty caps return (false, false, nil).
	sockEmpty := filepath.Join(dbusmock.ShortTempDir(t), "video-empty")
	var healCalls atomic.Int32
	ensureEmpty := func(stdcontext.Context) error {
		healCalls.Add(1)
		dbusmock.Start(t, sockEmpty, func(_ *dbusmock.Conn, _, member string, _ []any) ([]any, *dbus.Error) {
			switch member {
			case "QueryCaps":
				return []any{[]mockDecCapWire{}}, nil
			case "EncQueryCaps":
				return []any{[]mockEncCapWire{}}, nil
			default:
				return nil, dbusmock.ErrnoError(unix.ENOSYS, "unknown "+member)
			}
		})
		return nil
	}
	res, err := ProbeCodec(stdcontext.Background(), sockEmpty, ensureEmpty)
	if err != nil {
		t.Fatalf("ProbeCodec empty: %v", err)
	}
	if res.HasDecoder || res.HasEncoder || healCalls.Load() != 1 {
		t.Fatalf("ProbeCodec empty = %+v (heals=%d), want false/false/1", res, healCalls.Load())
	}

	// 2. Encoder caps containing ONLY AV1 must report HasEncoder == false.
	sockAV1 := filepath.Join(dbusmock.ShortTempDir(t), "video-av1")
	dbusmock.Start(t, sockAV1, func(_ *dbusmock.Conn, _, member string, _ []any) ([]any, *dbus.Error) {
		switch member {
		case "QueryCaps":
			return []any{[]mockDecCapWire{{CodecID: codecH264}}}, nil
		case "EncQueryCaps":
			return []any{[]mockEncCapWire{{CodecID: codecAV1}}}, nil
		default:
			return nil, dbusmock.ErrnoError(unix.ENOSYS, "unknown "+member)
		}
	})
	res2, err := ProbeCodec(stdcontext.Background(), sockAV1, nil)
	if err != nil {
		t.Fatalf("ProbeCodec av1: %v", err)
	}
	if !res2.HasDecoder || res2.HasEncoder {
		t.Fatalf("ProbeCodec av1 = %+v, want HasDecoder=true HasEncoder=false", res2)
	}
}

type chanVideoSink struct {
	stubVideoSink
	readyCh chan outputReadyEvent
}

func (s *chanVideoSink) onOutputReady(ev outputReadyEvent) {
	s.readyCh <- ev
}

func TestCodecOutputReadyAndFenceOverDbusWire(t *testing.T) {
	sock := filepath.Join(dbusmock.ShortTempDir(t), "codec-wire")
	dbusmock.Start(t, sock, func(conn *dbusmock.Conn, _, member string, _ []any) ([]any, *dbus.Error) {
		if member != "Flush" {
			return nil, dbusmock.ErrnoError(unix.ENOSYS, "unknown "+member)
		}
		efd, err := unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
		if err != nil {
			return nil, dbusmock.ErrnoError(unix.EIO, err.Error())
		}
		defer func() { _ = unix.Close(efd) }()
		dims := struct{ W, H, SY, SUV, UVOff uint32 }{1920, 1080, 1920, 1920, 1920 * 1080}
		crop := struct{ L, T, W, H uint32 }{4, 8, 1912, 1072}
		color := struct{ Std, Xfer, Range uint32 }{1, 3, 2}
		ahb := struct{ Pool, Buf, Gen uint64 }{7, 8, 9}
		_ = conn.Emit(
			codecObjectPath,
			InterfaceCodec1,
			"OutputReady",
			uint32(3), uint32(0xC0000009), uint32(pixFmtNV12), int64(42_000), uint32(0),
			dims, crop, color, ahb, []dbus.UnixFD{dbus.UnixFD(efd)},
		)
		return nil, nil
	})

	sink := &chanVideoSink{readyCh: make(chan outputReadyEvent, 2)}
	client, err := dialCodecClient(stdcontext.Background(), sock, nil, nil, sink, nil)
	if err != nil {
		t.Fatalf("dialCodecClient: %v", err)
	}
	defer client.close()

	if err := client.flush(); err != nil {
		t.Fatalf("flush: %v", err)
	}
	select {
	case ev := <-sink.readyCh:
		defer func() {
			if ev.fenceFD >= 0 {
				_ = unix.Close(ev.fenceFD)
			}
		}()
		if ev.capIndex != 3 || ev.frameHandle != 0xC0000009 || ev.width != 1920 || ev.height != 1080 ||
			ev.cropLeft != 4 || ev.cropTop != 8 || ev.cropWidth != 1912 || ev.cropHeight != 1072 ||
			ev.colorStd != 1 || ev.colorXfer != 3 || ev.colorRange != 2 ||
			ev.poolID != 7 || ev.bufID != 8 || ev.generation != 9 || ev.fenceFD < 0 {
			t.Fatalf("unexpected OutputReady wire payload: %+v", ev)
		}
		var counter [8]byte
		if n, err := unix.Read(ev.fenceFD, counter[:]); err != nil || n != 8 {
			t.Fatalf("fenceFD read = (%d, %v), want (8, nil)", n, err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for OutputReady signal over D-Bus wire")
	}
}

func TestDecoderOpenColorDefault(t *testing.T) {
	v := newVideoFD(nil)
	v.outFourCC = pixFmtH264
	v.caps = []codecCap{{codecID: codecH264, maxWidth: 1920, maxHeight: 1920}}
	mem := &usermem.BytesIO{Bytes: make([]byte, 512)}
	buf := mem.Bytes
	ctx := context.Background()
	const argOff = 64

	// Probing /dev/video32 via G_FMT and TRY_FMT(OUTPUT) before SourceChange must keep
	// colorspace=0 (V4L2_COLORSPACE_DEFAULT) so FFmpeg probing /dev/video32 before /dev/video33
	// does not poison its reused v4l2_format with REC709.
	clear(buf[argOff : argOff+sizeFormat])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	if err := v.ioctlGFmt(ctx, mem, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("G_FMT OUTPUT: %v", err)
	}
	if cs := hostdev.U32At(buf, argOff+offFormatFmt+16); cs != v4l2ColorspaceDefault {
		t.Fatalf("decoder open-time G_FMT colorspace = %d, want DEFAULT (%d)", cs, v4l2ColorspaceDefault)
	}

	clear(buf[argOff : argOff+sizeFormat])
	hostdev.Put32(buf, argOff, v4l2BufTypeVideoOutputMplane)
	hostdev.Put32(buf, argOff+offFormatFmt+8, pixFmtH264)
	if err := v.ioctlSetOrTryFmt(ctx, mem, hostarch.Addr(argOff), false); err != nil {
		t.Fatalf("TRY_FMT OUTPUT: %v", err)
	}
	if cs := hostdev.U32At(buf, argOff+offFormatFmt+16); cs != v4l2ColorspaceDefault {
		t.Fatalf("decoder open-time TRY_FMT colorspace = %d, want DEFAULT (%d)", cs, v4l2ColorspaceDefault)
	}
}

func writeMplaneQBufArgs(mem []byte, bufOff, planeOff int, bufType, memory, idx, bytesUsed, length, dataOffset uint32) {
	clear(mem[bufOff : bufOff+sizeBuffer])
	clear(mem[planeOff : planeOff+sizePlane])
	hostdev.Put32(mem, bufOff+0, idx)
	hostdev.Put32(mem, bufOff+4, bufType)
	hostdev.Put32(mem, bufOff+offBufMemory, memory)
	hostdev.Put64(mem, bufOff+offBufM, uint64(planeOff))
	hostdev.Put32(mem, bufOff+offBufLength, 1)
	hostdev.Put32(mem, planeOff+0, bytesUsed)
	hostdev.Put32(mem, planeOff+4, length)
	hostdev.Put32(mem, planeOff+offPlaneDataOff, dataOffset)
}

func setupDecoderForMmapOffsetTest(t *testing.T) (*videoFD, *atomic.Uint32, *atomic.Uint32) {
	t.Helper()
	sock := filepath.Join(dbusmock.ShortTempDir(t), "dec-offset")
	var lastOff, lastLen atomic.Uint32
	dbusmock.Start(t, sock, func(conn *dbusmock.Conn, _, member string, body []any) ([]any, *dbus.Error) {
		if member != "QueueInput" {
			return nil, nil
		}
		bufIdx, _ := body[0].(uint32)
		off, _ := body[1].(uint32)
		ln, _ := body[2].(uint32)
		lastOff.Store(off)
		lastLen.Store(ln)
		go func() {
			_ = conn.Emit(codecObjectPath, InterfaceCodec1, "InputDone", bufIdx, int32(0))
		}()
		return nil, nil
	})

	v := newVideoFD(NewDecoderDevice(sock, nil, nil))
	client, err := dialCodecClient(stdcontext.Background(), sock, nil, nil, v, nil)
	if err != nil {
		t.Fatalf("dialCodecClient: %v", err)
	}
	t.Cleanup(client.close)
	obj, err := allocMemfdMmapObject("test-dec-off", 1, 4096)
	if err != nil {
		t.Fatalf("allocMemfdMmapObject: %v", err)
	}
	t.Cleanup(func() { obj.DecRef(context.Background()) })

	v.client = client
	v.streamingOutput = true
	v.sessionCreated = true
	v.outSlots = []*outputSlot{{queueSlot: queueSlot{index: 0, length: 4096, obj: obj}}}
	return v, &lastOff, &lastLen
}

func TestDecoderMplaneDataOffsetValidationAndWireSlice(t *testing.T) {
	v, lastOff, lastLen := setupDecoderForMmapOffsetTest(t)
	mem := &usermem.BytesIO{Bytes: make([]byte, 1024)}
	ctx := context.Background()
	const bufOff, planeOff = 64, 256

	valid := []struct{ off, used, wantWireLen uint32 }{
		{0, 3072, 3072},
		{64, 3136, 3072},
		{1024, 4096, 3072},
		{0, 0, 0},
	}
	for _, tc := range valid {
		v.mu.Lock()
		v.outSlots[0].resetQueueState()
		v.doneOutput = nil
		v.mu.Unlock()

		writeMplaneQBufArgs(mem.Bytes, bufOff, planeOff, v4l2BufTypeVideoOutputMplane, v4l2MemoryMmap, 0, tc.used, 4096, tc.off)
		if err := v.ioctlQBuf(ctx, mem, hostarch.Addr(bufOff)); err != nil {
			t.Fatalf("decoder QBUF off=%d used=%d: %v", tc.off, tc.used, err)
		}
		if gotOff, gotUsed := hostdev.U32At(mem.Bytes, planeOff+offPlaneDataOff), hostdev.U32At(mem.Bytes, planeOff); gotOff != tc.off || gotUsed != tc.used {
			t.Fatalf("decoder QBUF echo = (off=%d, used=%d), want (%d, %d)", gotOff, gotUsed, tc.off, tc.used)
		}
		if lastOff.Load() != tc.off || lastLen.Load() != tc.wantWireLen {
			t.Fatalf("decoder QueueInput wire = (off=%d, len=%d), want (%d, %d)", lastOff.Load(), lastLen.Load(), tc.off, tc.wantWireLen)
		}
		if err := v.ioctlQueryBuf(ctx, mem, hostarch.Addr(bufOff)); err != nil {
			t.Fatalf("decoder QUERYBUF off=%d: %v", tc.off, err)
		}
		if gotOff := hostdev.U32At(mem.Bytes, planeOff+offPlaneDataOff); gotOff != tc.off {
			t.Fatalf("decoder QUERYBUF data_offset = %d, want %d", gotOff, tc.off)
		}
	}

	for _, tc := range [][2]uint32{{64, 0}, {64, 64}, {2000, 1000}, {0, 4097}} {
		v.mu.Lock()
		v.outSlots[0].resetQueueState()
		v.mu.Unlock()
		writeMplaneQBufArgs(mem.Bytes, bufOff, planeOff, v4l2BufTypeVideoOutputMplane, v4l2MemoryMmap, 0, tc[1], 4096, tc[0])
		if err := v.ioctlQBuf(ctx, mem, hostarch.Addr(bufOff)); !linuxerr.Equals(linuxerr.EINVAL, err) {
			t.Fatalf("decoder invalid QBUF off=%d used=%d err=%v, want EINVAL", tc[0], tc[1], err)
		}
	}
}

func setupEncoderForMmapOffsetTest(t *testing.T, mem *usermem.BytesIO, bufOff int) (*encoderFD, *codecClient, *hostdev.AhbBroker, *mockEncoderServer) {
	t.Helper()
	sock := filepath.Join(dbusmock.ShortTempDir(t), "enc-offset")
	srv := startMockEncoderServer(t, sock)
	broker := hostdev.NewAhbBroker()
	e := newEncoderFD(NewEncoderDevice(sock, nil, broker))
	client, err := dialCodecClient(stdcontext.Background(), sock, nil, broker, nil, e)
	if err != nil {
		t.Fatalf("dialCodecClient: %v", err)
	}
	rawCaps, err := client.queryEncCaps(stdcontext.Background())
	if err != nil {
		client.close()
		t.Fatalf("queryEncCaps: %v", err)
	}
	e.client = client
	e.caps = filterSupportedEncCaps(rawCaps)
	e.initFromCap(e.caps[0])

	ctx := context.Background()
	// Negotiate 192x224 NV12 (sizeimage=64512) -> MMAP slot length rounds up to 65536.
	clear(mem.Bytes[bufOff : bufOff+sizeFormat])
	hostdev.Put32(mem.Bytes, bufOff, v4l2BufTypeVideoOutputMplane)
	hostdev.Put32(mem.Bytes, bufOff+offFormatFmt+0, 192)
	hostdev.Put32(mem.Bytes, bufOff+offFormatFmt+4, 224)
	hostdev.Put32(mem.Bytes, bufOff+offFormatFmt+8, pixFmtNV12)
	if err := e.ioctlSetOrTryFmt(ctx, mem, hostarch.Addr(bufOff), true); err != nil {
		t.Fatalf("S_FMT 192x224 NV12: %v", err)
	}
	clear(mem.Bytes[bufOff : bufOff+sizeRequestBuffers])
	hostdev.Put32(mem.Bytes, bufOff+0, 2)
	hostdev.Put32(mem.Bytes, bufOff+4, v4l2BufTypeVideoOutputMplane)
	hostdev.Put32(mem.Bytes, bufOff+8, v4l2MemoryMmap)
	if err := e.ioctlReqBufs(ctx, mem, hostarch.Addr(bufOff)); err != nil {
		t.Fatalf("REQBUFS OUTPUT MMAP: %v", err)
	}
	e.streamingOutput = true
	e.sessionCreated = true
	return e, client, broker, srv
}

func TestEncoderMplaneDataOffsetMmapAndDmaBuf(t *testing.T) {
	mem := &usermem.BytesIO{Bytes: make([]byte, 1024)}
	ctx := context.Background()
	const bufOff, planeOff = 64, 256
	e, client, broker, srv := setupEncoderForMmapOffsetTest(t, mem, bufOff)
	defer client.close()
	defer func() {
		e.mu.Lock()
		e.freeOutputSlotsLocked(ctx)
		e.mu.Unlock()
	}()

	valid := []struct{ off, used, wantWireLen uint32 }{
		{0, 64512, 64512},
		{64, 64576, 64512},
		{1024, 65536, 64512},
		{0, 0, 64512},
	}
	for _, tc := range valid {
		e.mu.Lock()
		e.outSlots[0].resetQueueState()
		e.doneOutput = nil
		e.mu.Unlock()

		writeMplaneQBufArgs(mem.Bytes, bufOff, planeOff, v4l2BufTypeVideoOutputMplane, v4l2MemoryMmap, 0, tc.used, 65536, tc.off)
		if err := e.ioctlQBuf(nil, mem, hostarch.Addr(bufOff)); err != nil {
			t.Fatalf("encoder QBUF off=%d used=%d: %v", tc.off, tc.used, err)
		}
		waitForEncoderEvent(e, waiter.WritableEvents)
		if gotOff := hostdev.U32At(mem.Bytes, planeOff+offPlaneDataOff); gotOff != tc.off {
			t.Fatalf("encoder QBUF echo data_offset = %d, want %d", gotOff, tc.off)
		}
		srv.mu.Lock()
		gotWireOff, gotWireLen := srv.lastDataOffset, srv.lastInputLength
		srv.mu.Unlock()
		if gotWireOff != tc.off || gotWireLen != tc.wantWireLen {
			t.Fatalf("encoder EncQueueInput = (off=%d, len=%d), want (%d, %d)", gotWireOff, gotWireLen, tc.off, tc.wantWireLen)
		}
		if err := e.ioctlQueryBuf(ctx, mem, hostarch.Addr(bufOff)); err != nil {
			t.Fatalf("encoder QUERYBUF off=%d: %v", tc.off, err)
		}
		if gotOff := hostdev.U32At(mem.Bytes, planeOff+offPlaneDataOff); gotOff != tc.off {
			t.Fatalf("encoder QUERYBUF data_offset = %d, want %d", gotOff, tc.off)
		}
	}

	for _, tc := range [][2]uint32{{64, 0}, {64, 64}, {2000, 1000}, {0, 65537}} {
		e.mu.Lock()
		e.outSlots[0].resetQueueState()
		e.mu.Unlock()
		writeMplaneQBufArgs(mem.Bytes, bufOff, planeOff, v4l2BufTypeVideoOutputMplane, v4l2MemoryMmap, 0, tc[1], 65536, tc[0])
		if err := e.ioctlQBuf(nil, mem, hostarch.Addr(bufOff)); !linuxerr.Equals(linuxerr.EINVAL, err) {
			t.Fatalf("encoder invalid QBUF off=%d used=%d err=%v, want EINVAL", tc[0], tc[1], err)
		}
	}
	assertEncoderDmaBufDataOffset(t, client, broker, e, srv)
}

func assertEncoderDmaBufDataOffset(t *testing.T, client *codecClient, broker *hostdev.AhbBroker, e *encoderFD, srv *mockEncoderServer) {
	t.Helper()
	// Opaque AHB dma-bufs reject non-zero byte data_offset with EINVAL.
	localBuf := &videoDmaBufFD{frameHandle: 0xC000_0042, fenceFD: -1}
	if err := validateEncDmaBufPlane(localBuf, 0, 4096); err != nil {
		t.Fatalf("local AHB off=0: %v", err)
	}
	if err := validateEncDmaBufPlane(localBuf, 64, 4096); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("local AHB off=64 err=%v, want EINVAL", err)
	}
	if err := dispatchEncDmaBufInput(client, broker, e.consumerKey(), localBuf, encQueueInputParams{dataOffset: 64}); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("local AHB dispatch off=64 err=%v, want EINVAL", err)
	}
	gpu3D := &stubGpuExportDmaBuf{cpuFD: -1, importedFenceFD: -1}
	if err := validateEncDmaBufPlane(gpu3D, 64, 4096); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("gpu 3D AHB off=64 err=%v, want EINVAL", err)
	}

	// CPU-backed dma-buf forwards non-zero data_offset + payload length and rejects overflow.
	backing, err := hostdev.CreateMemfdBacking("test-cpu-dmabuf-off", 4096)
	if err != nil {
		t.Fatalf("CreateMemfdBacking: %v", err)
	}
	defer func() { _ = backing.Close() }()
	gpuDumb := &stubGpuExportDmaBuf{cpuFD: backing.FD(), cpuSize: 4096}
	if err := validateEncDmaBufPlane(gpuDumb, 64, 3136); err != nil {
		t.Fatalf("cpu dmabuf off=64 used=3136: %v", err)
	}
	if err := validateEncDmaBufPlane(gpuDumb, 0, 4097); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("cpu dmabuf overflow err=%v, want EINVAL", err)
	}
	if err := dispatchEncDmaBufInput(client, broker, e.consumerKey(), gpuDumb, encQueueInputParams{bufIndex: 0, dataOffset: 64, length: 3072}); err != nil {
		t.Fatalf("cpu dmabuf dispatch off=64 len=3072: %v", err)
	}
	srv.mu.Lock()
	gotOff, gotLen := srv.lastDataOffset, srv.lastInputLength
	srv.mu.Unlock()
	if gotOff != 64 || gotLen != 3072 {
		t.Fatalf("cpu dmabuf wire = (off=%d, len=%d), want (64, 3072)", gotOff, gotLen)
	}
	if err := dispatchEncDmaBufInput(client, broker, e.consumerKey(), gpuDumb, encQueueInputParams{bufIndex: 0, dataOffset: 1024, length: 3073}); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("cpu dmabuf dispatch overflow err=%v, want EINVAL", err)
	}
}
