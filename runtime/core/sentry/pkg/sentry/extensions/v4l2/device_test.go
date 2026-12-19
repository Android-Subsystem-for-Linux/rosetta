//go:build linux || android

package v4l2

import (
	stdcontext "context"
	"math"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

func startTestSeqpacketServer(t *testing.T, sockPath string, serveConn func(fd int)) {
	t.Helper()
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("socket: %v", err)
	}
	if err := unix.Bind(fd, &unix.SockaddrUnix{Name: sockPath}); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("bind(%s): %v", sockPath, err)
	}
	if err := unix.Listen(fd, 8); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("listen(%s): %v", sockPath, err)
	}
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		for {
			cfd, _, err := unix.Accept4(fd, unix.SOCK_CLOEXEC)
			if err != nil {
				return
			}
			wg.Add(1)
			go func(connFD int) {
				defer wg.Done()
				defer func() { _ = unix.Close(connFD) }()
				serveConn(connFD)
			}(cfd)
		}
	}()
	t.Cleanup(func() {
		_ = unix.Shutdown(fd, unix.SHUT_RDWR)
		_ = unix.Close(fd)
		wg.Wait()
	})
}

func recvTestSeqpacket(fd int, buf []byte) (int, []int, error) {
	oob := make([]byte, unix.CmsgSpace(4*4))
	n, oobn, _, _, err := unix.Recvmsg(fd, buf, oob, unix.MSG_CMSG_CLOEXEC)
	if err != nil || n == 0 {
		return n, nil, err
	}
	fds, parseErr := hostdev.ParseUnixRights(oob[:oobn], nil)
	if parseErr != nil {
		return 0, nil, parseErr
	}
	return n, fds, nil
}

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
		{name: "nv12m_720p", fourcc: pixFmtNV12M, stride: 1280, height: 720, want: 1382400, wantOK: true},
		{name: "yu12_vga", fourcc: pixFmtYU12, stride: 640, height: 480, want: 460800, wantOK: true},
		{name: "yuyv_vga", fourcc: pixFmtYUYV, stride: 640, height: 480, want: 614400, wantOK: true},
		{name: "abgr32_720p", fourcc: pixFmtABGR32, stride: 1280, height: 720, want: 3686400, wantOK: true},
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

	// 0-FD event with has_fence == 0 and populated pool/buf/generation fields.
	var msg [videoEvtOutputReadySize]byte
	put32(msg[:], videoOffOpcode, videoEvtOutputReady)
	put32(msg[:], videoEvtOutOffCapIndex, 2)
	put32(msg[:], videoEvtOutOffFrameHandle, 0xC0000005)
	put32(msg[:], videoEvtOutOffHasFence, 0)
	put64(msg[:], videoEvtOutOffPoolID, 11)
	put64(msg[:], videoEvtOutOffBufID, 22)
	put64(msg[:], videoEvtOutOffGeneration, 33)
	c.dispatchOutputReady(msg[:], nil)
	if len(sink.ready) != 1 || sink.ready[0].fenceFD != -1 || sink.ready[0].frameHandle != 0xC0000005 ||
		sink.ready[0].poolID != 11 || sink.ready[0].bufID != 22 || sink.ready[0].generation != 33 {
		t.Fatalf("unexpected 0-FD event: %+v", sink.ready)
	}

	// 1-FD event with has_fence == 1.
	efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
	if err != nil {
		t.Fatalf("Eventfd: %v", err)
	}
	put32(msg[:], videoEvtOutOffHasFence, 1)
	c.dispatchOutputReady(msg[:], []int{efd})
	if len(sink.ready) != 2 || sink.ready[1].fenceFD != efd {
		_ = unix.Close(efd)
		t.Fatalf("unexpected 1-FD event: %+v", sink.ready)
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

func TestProbeCodecEmptySelfHealAndAV1Filtering(t *testing.T) {
	// 1. Self-heal on ENOENT starts the server on demand; empty caps return (false, false, nil).
	sockEmpty := filepath.Join(t.TempDir(), "video-empty")
	var healCalls atomic.Int32
	ensureEmpty := func(stdcontext.Context) error {
		healCalls.Add(1)
		startTestSeqpacketServer(t, sockEmpty, func(fd int) {
			buf := make([]byte, 4096)
			for {
				n, fds, err := recvTestSeqpacket(fd, buf)
				hostdev.CloseFDs(fds)
				if err != nil || n < videoMsgHdrSize {
					return
				}
				op := u32At(buf, videoOffOpcode)
				seq := u32At(buf, videoOffSeq)
				var resp [videoRespCapsHdrSize]byte
				if op == videoCmdQueryCaps {
					put32(resp[:], videoOffOpcode, videoRespCaps)
				} else {
					put32(resp[:], videoOffOpcode, videoRespEncCaps)
				}
				put32(resp[:], videoOffSeq, seq)
				_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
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
	sockAV1 := filepath.Join(t.TempDir(), "video-av1")
	startTestSeqpacketServer(t, sockAV1, func(fd int) {
		buf := make([]byte, 4096)
		for {
			n, fds, err := recvTestSeqpacket(fd, buf)
			hostdev.CloseFDs(fds)
			if err != nil || n < videoMsgHdrSize {
				return
			}
			op := u32At(buf, videoOffOpcode)
			seq := u32At(buf, videoOffSeq)
			if op == videoCmdQueryCaps {
				var resp [videoRespCapsHdrSize + videoCodecCapSize]byte
				put32(resp[:], videoOffOpcode, videoRespCaps)
				put32(resp[:], videoOffSeq, seq)
				put32(resp[:], videoRespCapsOffCount, 1)
				put32(resp[:], videoRespCapsHdrSize+videoCapOffCodecID, codecH264)
				_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
			} else if op == videoEncCmdQueryCaps {
				var resp [videoRespCapsHdrSize + videoEncCapSize]byte
				put32(resp[:], videoOffOpcode, videoRespEncCaps)
				put32(resp[:], videoOffSeq, seq)
				put32(resp[:], videoRespCapsOffCount, 1)
				put32(resp[:], videoRespCapsHdrSize+videoEncCapOffCodecID, codecAV1)
				_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
			}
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
