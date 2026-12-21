//go:build linux

package interop_test

import (
	stdctx "context"
	"encoding/binary"
	"path/filepath"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/v4l2"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	cameraInteropRunfile = "_main/runtime/camera/rust/camera_interop_server"

	v4l2SFmt     = 0xc0d05605
	v4l2ReqBufs  = 0xc0145608
	v4l2QBuf     = 0xc058560f
	v4l2DQBuf    = 0xc0585611
	v4l2StreamOn = 0x40045612

	v4l2SizeFormat     = 208
	v4l2SizeReqBufs    = 20
	v4l2SizeBuffer     = 88
	v4l2OffFormatFmt   = 8
	v4l2OffBufBytes    = 8
	v4l2OffBufTime     = 24
	v4l2OffBufMemory   = 60
	v4l2BufTypeCapture = 1
	v4l2MemoryMmap     = 1
	v4l2PixFmtNV12     = 0x3231564e
)

func TestCameraInteropEndToEnd(t *testing.T) {
	sock := filepath.Join(shortSockDir(t, "rust-cam"), "rust-cam.sock")
	srv := startRustServer(t, cameraInteropRunfile, sock, "QUIT\n")

	infos, err := v4l2.ProbeCameras(stdctx.Background(), sock, nil)
	if err != nil || len(infos) != 1 || infos[0].Name != "Interop Back Camera" || len(infos[0].Sizes) != 2 {
		t.Fatalf("Rust ProbeCameras = (%+v, %v)", infos, err)
	}

	env := newInteropEnv(t, func(k *kernel.Kernel) error {
		dev := v4l2.NewCameraDevice(sock, 0, infos[0], nil, nil)
		return dev.Register(k.VFS())
	})
	camFD := env.openDev(t, "/video0")
	defer camFD.DecRef(env.task)

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	const argOff = 64

	// Select 640x480 NV12 via VIDIOC_S_FMT to match the interop server's pushed frame.
	clear(buf[argOff : argOff+v4l2SizeFormat])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], v4l2BufTypeCapture)
	binary.LittleEndian.PutUint32(buf[argOff+v4l2OffFormatFmt:argOff+v4l2OffFormatFmt+4], 640)
	binary.LittleEndian.PutUint32(buf[argOff+v4l2OffFormatFmt+4:argOff+v4l2OffFormatFmt+8], 480)
	binary.LittleEndian.PutUint32(buf[argOff+v4l2OffFormatFmt+8:argOff+v4l2OffFormatFmt+12], v4l2PixFmtNV12)
	if err := invokeIoctl(t, env.task, camFD, mem, v4l2SFmt, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("VIDIOC_S_FMT: %v", err)
	}

	clear(buf[argOff : argOff+v4l2SizeReqBufs])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], v4l2BufTypeCapture)
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], v4l2MemoryMmap)
	if err := invokeIoctl(t, env.task, camFD, mem, v4l2ReqBufs, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("VIDIOC_REQBUFS: %v", err)
	}

	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], v4l2BufTypeCapture)
	if err := invokeIoctl(t, env.task, camFD, mem, v4l2StreamOn, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("VIDIOC_STREAMON: %v", err)
	}

	clear(buf[argOff : argOff+v4l2SizeBuffer])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], v4l2BufTypeCapture)
	binary.LittleEndian.PutUint32(buf[argOff+v4l2OffBufMemory:argOff+v4l2OffBufMemory+4], v4l2MemoryMmap)
	if err := invokeIoctl(t, env.task, camFD, mem, v4l2QBuf, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("VIDIOC_QBUF: %v", err)
	}

	w, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	if err := camFD.EventRegister(&w); err != nil {
		t.Fatalf("EventRegister(ReadableEvents): %v", err)
	}
	srv.sendCmd(t, "PUSH_CPU_FRAME\n")
	select {
	case <-ch:
	case <-time.After(3 * time.Second):
		camFD.EventUnregister(&w)
		t.Fatal("timed out waiting for Rust FrameReady signal")
	}
	camFD.EventUnregister(&w)

	clear(buf[argOff : argOff+v4l2SizeBuffer])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], v4l2BufTypeCapture)
	if err := invokeIoctl(t, env.task, camFD, mem, v4l2DQBuf, hostarch.Addr(argOff)); err != nil {
		t.Fatalf("VIDIOC_DQBUF: %v", err)
	}
	bytesUsed := binary.LittleEndian.Uint32(buf[argOff+v4l2OffBufBytes : argOff+v4l2OffBufBytes+4])
	tvSec := binary.LittleEndian.Uint64(buf[argOff+v4l2OffBufTime : argOff+v4l2OffBufTime+8])
	tvUsec := binary.LittleEndian.Uint64(buf[argOff+v4l2OffBufTime+8 : argOff+v4l2OffBufTime+16])
	if bytesUsed != 640*480*3/2 || tvSec != 0 || tvUsec != 987_654 {
		t.Fatalf("VIDIOC_DQBUF metadata = (bytesUsed=%d, ts=%d.%06d)", bytesUsed, tvSec, tvUsec)
	}

	ew, ech := waiter.NewChannelEntry(waiter.EventErr)
	if err := camFD.EventRegister(&ew); err != nil {
		t.Fatalf("EventRegister(EventErr): %v", err)
	}
	srv.sendCmd(t, "PUSH_EACCES\n")
	select {
	case <-ech:
	case <-time.After(3 * time.Second):
		camFD.EventUnregister(&ew)
		t.Fatal("timed out waiting for Rust StreamError signal")
	}
	camFD.EventUnregister(&ew)

	clear(buf[argOff : argOff+v4l2SizeBuffer])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], v4l2BufTypeCapture)
	if err := invokeIoctl(t, env.task, camFD, mem, v4l2DQBuf, hostarch.Addr(argOff)); !linuxerr.Equals(linuxerr.EACCES, err) {
		t.Fatalf("VIDIOC_DQBUF after Rust StreamError = %v, want EACCES", err)
	}
}
