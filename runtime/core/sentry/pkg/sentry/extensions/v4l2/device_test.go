//go:build linux || android

package v4l2

import (
	"math"
	"testing"

	"golang.org/x/sys/unix"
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
		{name: "nv12_odd_both", fourcc: pixFmtNV12, stride: 17, height: 11, want: 295, wantOK: true},
		{name: "nv12_odd_width", fourcc: pixFmtNV12, stride: 19, height: 12, want: 348, wantOK: true},
		{name: "nv12_odd_height", fourcc: pixFmtNV12, stride: 18, height: 13, want: 360, wantOK: true},
		{name: "p010_1080p", fourcc: pixFmtP010, stride: 1920, height: 1080, want: 6220800, wantOK: true},
		{name: "nv12_overflow", fourcc: pixFmtNV12, stride: math.MaxUint32, height: math.MaxUint32, want: 0, wantOK: false},
		{name: "p010_overflow", fourcc: pixFmtP010, stride: math.MaxUint32, height: math.MaxUint32, want: 0, wantOK: false},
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

func TestDispatchOutputReadyZeroAndOneFenceFD(t *testing.T) {
	sink := &stubVideoSink{}
	c := &videoClient{sink: sink}

	// 0-FD event with has_fence == 0.
	var msg [videoEvtOutputReadySize]byte
	put32(msg[:], videoOffOpcode, videoEvtOutputReady)
	put32(msg[:], videoEvtOutOffCapIndex, 2)
	put32(msg[:], videoEvtOutOffFrameHandle, 0xC0000005)
	put32(msg[:], videoEvtOutOffHasFence, 0)
	c.dispatchOutputReady(msg[:], nil)
	if len(sink.ready) != 1 || sink.ready[0].fenceFD != -1 || sink.ready[0].frameHandle != 0xC0000005 {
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
