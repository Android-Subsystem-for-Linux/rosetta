//go:build linux || android

package boot

import (
	"encoding/binary"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	testV4L2QueryCap       = 0x80685600
	testV4L2EnumFmt        = 0xc0405602
	testV4L2SFmt           = 0xc0d05605
	testV4L2ReqBufs        = 0xc0145608
	testV4L2QBuf           = 0xc058560f
	testV4L2ExpBuf         = 0xc0405610
	testV4L2DQBuf          = 0xc0585611
	testV4L2StreamOn       = 0x40045612
	testV4L2GCtrl          = 0xc008561b
	testV4L2SubscribeEvent = 0x4020565a
	testV4L2DQEvent        = 0x80885659
	testV4L2DecoderCmd     = 0xc0485660
	testDmaBufExportSync   = 0xc0086202
)

type mockVideoServer struct {
	sockPath   string
	hasDecoder bool
	hasEncoder bool

	mu                 sync.Mutex
	encInputs          int
	lastEncKind        uint32
	lastEncPeerChannel uint64
	lastEncPoolID      uint64
	lastEncBufID       uint64
	lastEncGeneration  uint64
}

func startMockVideoServer(t *testing.T, sockPath string, hasDecoder, hasEncoder bool) *mockVideoServer {
	t.Helper()
	s := &mockVideoServer{
		sockPath:   sockPath,
		hasDecoder: hasDecoder,
		hasEncoder: hasEncoder,
	}
	startSeqpacketMockServer(t, sockPath, s.serveConn)
	return s
}

func (s *mockVideoServer) serveConn(fd int) {
	buf := make([]byte, 4096)
	oob := make([]byte, unix.CmsgSpace(4*4))
	var pendingCap, pendingEncCap uint32
	hasCap, hasEncCap := false, false
	for {
		n, rfds, err := recvSeqpacketMsg(fd, buf, oob)
		for _, rfd := range rfds {
			_ = unix.Close(rfd)
		}
		if err != nil || n < 8 {
			return
		}
		op := binary.LittleEndian.Uint32(buf[0:4])
		seq := binary.LittleEndian.Uint32(buf[4:8])
		switch op {
		case 0x0501: // VIDEO_CMD_QUERY_CAPS
			s.replyDecCaps(fd, seq)
		case 0x0521: // VIDEO_ENC_CMD_QUERY_CAPS
			s.replyEncCaps(fd, seq)
		case 0x0512: // VIDEO_CMD_ATTACH_AHB_PRODUCER
			var resp [24]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3510)
			binary.LittleEndian.PutUint32(resp[4:8], seq)
			binary.LittleEndian.PutUint64(resp[16:24], 77)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x0502, 0x0506, 0x0509, 0x0522, 0x0523, 0x0524, 0x0527, 0x0529, 0x052A:
			sendMockVideoOK(fd, seq)
		case 0x0503: // VIDEO_CMD_QUEUE_INPUT
			s.handleDecQueueInput(fd, buf[:n], pendingCap, &hasCap)
		case 0x0504: // VIDEO_CMD_QUEUE_CAPTURE
			pendingCap = binary.LittleEndian.Uint32(buf[8:12])
			hasCap = true
		case 0x0507, 0x0528: // VIDEO_CMD_DRAIN, VIDEO_ENC_CMD_DRAIN
			sendMockVideoOK(fd, seq)
			var eos [8]byte
			binary.LittleEndian.PutUint32(eos[0:4], 0x4504)
			_ = unix.Sendmsg(fd, eos[:], nil, nil, 0)
		case 0x0525: // VIDEO_ENC_CMD_QUEUE_INPUT
			s.handleEncQueueInput(fd, buf[:n], pendingEncCap, &hasEncCap)
		case 0x0526: // VIDEO_ENC_CMD_QUEUE_CAPTURE
			pendingEncCap = binary.LittleEndian.Uint32(buf[8:12])
			hasEncCap = true
		}
	}
}

func sendMockVideoOK(fd int, seq uint32) {
	var resp [16]byte
	binary.LittleEndian.PutUint32(resp[0:4], 0x3500)
	binary.LittleEndian.PutUint32(resp[4:8], seq)
	_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
}

func (s *mockVideoServer) replyDecCaps(fd int, seq uint32) {
	if !s.hasDecoder {
		var resp [16]byte
		binary.LittleEndian.PutUint32(resp[0:4], 0x3501)
		binary.LittleEndian.PutUint32(resp[4:8], seq)
		_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		return
	}
	var resp [32]byte
	binary.LittleEndian.PutUint32(resp[0:4], 0x3501)
	binary.LittleEndian.PutUint32(resp[4:8], seq)
	binary.LittleEndian.PutUint32(resp[8:12], 1)
	binary.LittleEndian.PutUint32(resp[16:20], 1) // H264
	binary.LittleEndian.PutUint32(resp[20:24], 3840)
	binary.LittleEndian.PutUint32(resp[24:28], 2160)
	_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
}

func (s *mockVideoServer) replyEncCaps(fd int, seq uint32) {
	if !s.hasEncoder {
		var resp [16]byte
		binary.LittleEndian.PutUint32(resp[0:4], 0x3521)
		binary.LittleEndian.PutUint32(resp[4:8], seq)
		_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		return
	}
	var resp [56]byte
	binary.LittleEndian.PutUint32(resp[0:4], 0x3521)
	binary.LittleEndian.PutUint32(resp[4:8], seq)
	binary.LittleEndian.PutUint32(resp[8:12], 1)
	binary.LittleEndian.PutUint32(resp[16:20], 1)          // H264
	binary.LittleEndian.PutUint32(resp[20:24], 3840)       // max_width
	binary.LittleEndian.PutUint32(resp[24:28], 2160)       // max_height
	binary.LittleEndian.PutUint32(resp[28:32], 128)        // min_width
	binary.LittleEndian.PutUint32(resp[32:36], 128)        // min_height
	binary.LittleEndian.PutUint32(resp[36:40], 16)         // width_alignment
	binary.LittleEndian.PutUint32(resp[40:44], 16)         // height_alignment
	binary.LittleEndian.PutUint32(resp[44:48], 50_000_000) // max_bitrate
	binary.LittleEndian.PutUint32(resp[48:52], 60)         // max_fps
	binary.LittleEndian.PutUint32(resp[52:56], 3)          // CBR | VBR
	_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
}

func (s *mockVideoServer) handleDecQueueInput(fd int, msg []byte, pendingCap uint32, hasCap *bool) {
	bufIdx := binary.LittleEndian.Uint32(msg[8:12])
	ptsUs := int64(binary.LittleEndian.Uint64(msg[24:32]))
	var done [16]byte
	binary.LittleEndian.PutUint32(done[0:4], 0x4501)
	binary.LittleEndian.PutUint32(done[8:12], bufIdx)
	_ = unix.Sendmsg(fd, done[:], nil, nil, 0)

	var sc [52]byte
	binary.LittleEndian.PutUint32(sc[0:4], 0x4503)
	binary.LittleEndian.PutUint32(sc[8:12], 1280)
	binary.LittleEndian.PutUint32(sc[12:16], 720)
	binary.LittleEndian.PutUint32(sc[24:28], 1280)
	binary.LittleEndian.PutUint32(sc[28:32], 720)
	binary.LittleEndian.PutUint32(sc[32:36], 0x3231564e)
	binary.LittleEndian.PutUint32(sc[48:52], 6)
	_ = unix.Sendmsg(fd, sc[:], nil, nil, 0)

	if *hasCap {
		sendMockOutputReady(fd, pendingCap, ptsUs, pendingCap == 1)
		*hasCap = false
	}
}

func (s *mockVideoServer) handleEncQueueInput(fd int, msg []byte, pendingCap uint32, hasCap *bool) {
	if len(msg) < 88 {
		return
	}
	bufIdx := binary.LittleEndian.Uint32(msg[8:12])
	ptsUs := int64(binary.LittleEndian.Uint64(msg[40:48]))
	s.mu.Lock()
	s.encInputs++
	s.lastEncKind = binary.LittleEndian.Uint32(msg[12:16])
	s.lastEncPeerChannel = binary.LittleEndian.Uint64(msg[56:64])
	s.lastEncPoolID = binary.LittleEndian.Uint64(msg[64:72])
	s.lastEncBufID = binary.LittleEndian.Uint64(msg[72:80])
	s.lastEncGeneration = binary.LittleEndian.Uint64(msg[80:88])
	s.mu.Unlock()

	var done [24]byte
	binary.LittleEndian.PutUint32(done[0:4], 0x4521)
	binary.LittleEndian.PutUint32(done[8:12], bufIdx)
	_ = unix.Sendmsg(fd, done[:], nil, nil, 0)

	if *hasCap {
		var out [32]byte
		binary.LittleEndian.PutUint32(out[0:4], 0x4522)
		binary.LittleEndian.PutUint32(out[8:12], pendingCap)
		binary.LittleEndian.PutUint32(out[12:16], 64)
		binary.LittleEndian.PutUint32(out[16:20], 1) // KEYFRAME
		binary.LittleEndian.PutUint64(out[24:32], uint64(ptsUs))
		_ = unix.Sendmsg(fd, out[:], nil, nil, 0)
		*hasCap = false
	}
}

func sendMockOutputReady(fd int, capIndex uint32, ptsUs int64, withFence bool) {
	var out [112]byte
	binary.LittleEndian.PutUint32(out[0:4], 0x4502)
	binary.LittleEndian.PutUint32(out[8:12], capIndex)
	binary.LittleEndian.PutUint32(out[12:16], 0xC0000001+capIndex)
	binary.LittleEndian.PutUint32(out[16:20], 1280)
	binary.LittleEndian.PutUint32(out[20:24], 720)
	binary.LittleEndian.PutUint32(out[24:28], 1280)
	binary.LittleEndian.PutUint32(out[28:32], 1280)
	binary.LittleEndian.PutUint32(out[32:36], 1280*720)
	binary.LittleEndian.PutUint32(out[36:40], 0x3231564e)
	binary.LittleEndian.PutUint64(out[40:48], uint64(ptsUs))
	binary.LittleEndian.PutUint32(out[60:64], 1280)
	binary.LittleEndian.PutUint32(out[64:68], 720)
	binary.LittleEndian.PutUint64(out[88:96], 1)
	binary.LittleEndian.PutUint64(out[96:104], uint64(capIndex+1))
	binary.LittleEndian.PutUint64(out[104:112], 1)
	if withFence {
		efd, err := unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
		if err != nil {
			return
		}
		defer func() { _ = unix.Close(efd) }()
		binary.LittleEndian.PutUint32(out[80:84], 1)
		_ = unix.Sendmsg(fd, out[:], unix.UnixRights(efd), nil, 0)
		return
	}
	_ = unix.Sendmsg(fd, out[:], nil, nil, 0)
}

func TestV4L2DeviceDecodeAndExportLifecycle(t *testing.T) {
	srv := startMockKumquatServerWithCaps(t, true, false)
	codecSock := filepath.Join(t.TempDir(), "video")
	startMockVideoServer(t, codecSock, true, true)

	r, ctx, root, task := stageTestRuntime(
		t,
		"v4l2-probe",
		map[string]string{
			"dev.asl.virtgpu.socket": srv.sockPath,
			"dev.asl.codec.socket":   codecSock,
		},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)

	env, err := r.applyGraphicsEnv([]string{"FOO=1"})
	if err != nil {
		t.Fatalf("applyGraphicsEnv: %v", err)
	}
	if got := envValue(env, "LIBVA_DRIVER_NAME"); got != "asl" {
		t.Fatalf("LIBVA_DRIVER_NAME = %q, want asl", got)
	}
	wantDri := assets.OptMountPath + "/codec/lib/dri"
	if got := envValue(env, "LIBVA_DRIVERS_PATH"); got != wantDri {
		t.Fatalf("LIBVA_DRIVERS_PATH = %q, want %q", got, wantDri)
	}

	assertV4L2DeviceNode(t, r, root, "/dev/video32", 32, ":m2m:")
	assertV4L2DeviceNode(t, r, root, "/dev/video33", 33, ":m2m:")

	vfsObj := r.Kernel.VFS()
	devPop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/video32")}
	vfd, err := vfsObj.OpenAt(ctx, r.RootCreds, devPop, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open /dev/video32: %v", err)
	}
	defer vfd.DecRef(ctx)

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	runDecodeAndPrimeImport(t, r, root, task, vfd, mem)
	runFencedDecodeAndDrain(t, task, vfd, mem)
}

func assertV4L2DeviceNode(t *testing.T, r *Runtime, root vfs.VirtualDentry, devPath string, minor uint32, wantCap string) {
	t.Helper()
	ctx := r.Kernel.SupervisorContext()
	vfsObj := r.Kernel.VFS()
	pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(devPath)}
	st, err := vfsObj.StatAt(ctx, r.RootCreds, pop, &vfs.StatOptions{})
	if err != nil || st.Mode&linux.S_IFMT != linux.S_IFCHR || st.RdevMajor != 81 || st.RdevMinor != minor {
		t.Fatalf("stat %s: st=%+v err=%v", devPath, st, err)
	}
	name := filepath.Base(devPath)
	wantDev := "81:" + strings.TrimPrefix(name, "video")
	sysDev, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/class/video4linux/"+name+"/dev")
	if err != nil || sysDev != wantDev+"\n" {
		t.Fatalf("/sys/class/video4linux/%s/dev = %q, err=%v", name, sysDev, err)
	}
	for _, sysPath := range []string{"/sys/class/video4linux/" + name, "/sys/dev/char/" + wantDev} {
		sfs, err := vfsObj.StatFSAt(ctx, r.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(sysPath)})
		if err != nil || sfs.Type != linux.SYSFS_MAGIC {
			t.Fatalf("StatFSAt(%s) = %#x, %v; want SYSFS_MAGIC", sysPath, sfs.Type, err)
		}
	}
	udevData, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/run/udev/data/c"+wantDev)
	if err != nil || !strings.Contains(udevData, "E:ID_V4L_CAPABILITIES="+wantCap+"\n") {
		t.Fatalf("/run/udev/data/c%s = %q, err=%v", wantDev, udevData, err)
	}
}

func runDecodeAndPrimeImport(t *testing.T, r *Runtime, root vfs.VirtualDentry, task *kernel.Task, vfd *vfs.FileDescription, mem *usermem.BytesIO) {
	t.Helper()
	buf := mem.Bytes
	const argOff = 64
	const planeOff = 512

	invokeIoctl(t, task, vfd, mem, testV4L2QueryCap, testAddr(argOff))
	if got := string(buf[argOff : argOff+9]); got != "asl_video" {
		t.Fatalf("driver = %q, want asl_video", got)
	}
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 10)
	invokeIoctl(t, task, vfd, mem, testV4L2EnumFmt, testAddr(argOff))
	if got := binary.LittleEndian.Uint32(buf[argOff+44 : argOff+48]); got != 0x34363248 {
		t.Fatalf("enum fmt fourcc = %#x, want H264", got)
	}
	clear(buf[argOff : argOff+32])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 5)
	invokeIoctl(t, task, vfd, mem, testV4L2SubscribeEvent, testAddr(argOff))

	for _, qType := range []uint32{10, 9} {
		clear(buf[argOff : argOff+20])
		binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 2)
		binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], qType)
		binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 1)
		invokeIoctl(t, task, vfd, mem, testV4L2ReqBufs, testAddr(argOff))
		binary.LittleEndian.PutUint32(buf[argOff:argOff+4], qType)
		invokeIoctl(t, task, vfd, mem, testV4L2StreamOn, testAddr(argOff))
	}

	queueMplaneBuf(t, task, vfd, mem, argOff, planeOff, 0, 9, 1, 0, 0)
	queueMplaneBuf(t, task, vfd, mem, argOff, planeOff, 0, 10, 1, 1, 128)
	dequeueMplaneBuf(t, task, vfd, mem, argOff, planeOff, 10)
	dequeueMplaneBuf(t, task, vfd, mem, argOff, planeOff, 9)
	if tvSec := int64(binary.LittleEndian.Uint64(buf[argOff+24 : argOff+32])); tvSec != 1 {
		t.Fatalf("capture pts tv_sec = %d, want 1", tvSec)
	}

	if vfd.Readiness(waiter.EventPri)&waiter.EventPri == 0 {
		t.Fatalf("expected EPOLLPRI for SOURCE_CHANGE event")
	}
	clear(buf[argOff : argOff+136])
	invokeIoctl(t, task, vfd, mem, testV4L2DQEvent, testAddr(argOff))
	if evType := binary.LittleEndian.Uint32(buf[argOff : argOff+4]); evType != 5 {
		t.Fatalf("DQEVENT type = %d, want 5", evType)
	}
	clear(buf[argOff : argOff+8])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 0x00980927)
	invokeIoctl(t, task, vfd, mem, testV4L2GCtrl, testAddr(argOff))
	if minBufs := binary.LittleEndian.Uint32(buf[argOff+4 : argOff+8]); minBufs != 6 {
		t.Fatalf("MIN_BUFFERS_FOR_CAPTURE = %d, want 6", minBufs)
	}

	expFDNum := exportV4L2Buf(t, task, vfd, mem, argOff, 9, 0)
	expFile := task.GetFile(expFDNum)
	if expFile == nil {
		t.Fatalf("exported dmabuf fd %d missing", expFDNum)
	}
	defer expFile.DecRef(task)

	cardFD, err := r.Kernel.VFS().OpenAt(task, r.TaskCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/dev/dri/card0"),
	}, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open /dev/dri/card0: %v", err)
	}
	defer cardFD.DecRef(task)

	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], uint32(expFDNum))
	invokeIoctl(t, task, cardFD, mem, testIocPrimeFDToHandle, testAddr(argOff))
	gemHandle := binary.LittleEndian.Uint32(buf[argOff : argOff+4])
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], gemHandle)
	invokeIoctl(t, task, cardFD, mem, testIocVirtgpuResInfo, testAddr(argOff))
	if resHandle := binary.LittleEndian.Uint32(buf[argOff+4 : argOff+8]); resHandle != 0xC0000001 {
		t.Fatalf("RESOURCE_INFO res_handle = %#x, want 0xC0000001", resHandle)
	}
}

func runFencedDecodeAndDrain(t *testing.T, task *kernel.Task, vfd *vfs.FileDescription, mem *usermem.BytesIO) {
	t.Helper()
	buf := mem.Bytes
	const argOff = 64
	const planeOff = 512

	queueMplaneBuf(t, task, vfd, mem, argOff, planeOff, 1, 9, 1, 0, 0)
	queueMplaneBuf(t, task, vfd, mem, argOff, planeOff, 1, 10, 1, 2, 128)
	dequeueMplaneBuf(t, task, vfd, mem, argOff, planeOff, 10)
	dequeueMplaneBuf(t, task, vfd, mem, argOff, planeOff, 9)

	expFD1Num := exportV4L2Buf(t, task, vfd, mem, argOff, 9, 1)
	expFile1 := task.GetFile(expFD1Num)
	if expFile1 == nil {
		t.Fatalf("exported fenced dmabuf fd %d missing", expFD1Num)
	}
	defer expFile1.DecRef(task)

	clear(buf[argOff : argOff+8])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1) // DMA_BUF_SYNC_READ
	invokeIoctl(t, task, expFile1, mem, testDmaBufExportSync, testAddr(argOff))
	syncFDNum := int32(binary.LittleEndian.Uint32(buf[argOff+4 : argOff+8]))
	syncFile := task.GetFile(syncFDNum)
	if syncFile == nil {
		t.Fatalf("exported sync_file fd %d missing", syncFDNum)
	}
	defer syncFile.DecRef(task)
	if syncFile.Readiness(waiter.ReadableEvents)&waiter.ReadableEvents == 0 {
		t.Fatalf("expected signaled sync_file readiness from 1-FD OUTPUT_READY")
	}

	clear(buf[argOff : argOff+72])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1) // V4L2_DEC_CMD_STOP
	invokeIoctl(t, task, vfd, mem, testV4L2DecoderCmd, testAddr(argOff))
	clear(buf[argOff : argOff+88])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 9)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	var args arch.SyscallArguments
	args[1].Value = testV4L2DQBuf
	args[2].Value = uintptr(testAddr(argOff))
	if _, err := vfd.Ioctl(task, mem, 0, args); !linuxerr.Equals(linuxerr.EPIPE, err) {
		t.Fatalf("expected EPIPE after EOS drain, got %v", err)
	}
}

func queueMplaneBuf(t *testing.T, task *kernel.Task, fd *vfs.FileDescription, mem *usermem.BytesIO, argOff, planeOff int, index, bufType, memory uint32, ptsSec uint64, bytesUsed uint32) {
	t.Helper()
	buf := mem.Bytes
	clear(buf[argOff : argOff+88])
	clear(buf[planeOff : planeOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], index)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], bufType)
	binary.LittleEndian.PutUint64(buf[argOff+24:argOff+32], ptsSec)
	binary.LittleEndian.PutUint32(buf[argOff+60:argOff+64], memory)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	binary.LittleEndian.PutUint32(buf[planeOff:planeOff+4], bytesUsed)
	invokeIoctl(t, task, fd, mem, testV4L2QBuf, testAddr(argOff))
}

func dequeueMplaneBuf(t *testing.T, task *kernel.Task, fd *vfs.FileDescription, mem *usermem.BytesIO, argOff, planeOff int, bufType uint32) {
	t.Helper()
	buf := mem.Bytes
	clear(buf[argOff : argOff+88])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], bufType)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	invokeIoctl(t, task, fd, mem, testV4L2DQBuf, testAddr(argOff))
}

func exportV4L2Buf(t *testing.T, task *kernel.Task, fd *vfs.FileDescription, mem *usermem.BytesIO, argOff int, bufType, index uint32) int32 {
	t.Helper()
	buf := mem.Bytes
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], bufType)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], index)
	binary.LittleEndian.PutUint32(buf[argOff+12:argOff+16], linux.O_CLOEXEC)
	invokeIoctl(t, task, fd, mem, testV4L2ExpBuf, testAddr(argOff))
	return int32(binary.LittleEndian.Uint32(buf[argOff+16 : argOff+20]))
}
