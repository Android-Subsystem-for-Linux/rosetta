//go:build linux || android

package boot

import (
	"encoding/binary"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/dbusmock"
	"github.com/godbus/dbus/v5"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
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
	pendingCap         map[*dbusmock.Conn]uint32
	pendingEncCap      map[*dbusmock.Conn]uint32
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
		sockPath:      sockPath,
		hasDecoder:    hasDecoder,
		hasEncoder:    hasEncoder,
		pendingCap:    make(map[*dbusmock.Conn]uint32),
		pendingEncCap: make(map[*dbusmock.Conn]uint32),
	}
	dbusmock.Start(t, sockPath, s.handleDbus)
	return s
}

func (s *mockVideoServer) handleDbus(conn *dbusmock.Conn, _, member string, body []any) ([]any, *dbus.Error) {
	switch member {
	case "QueryCaps":
		type decCap struct {
			CodecID, MaxWidth, MaxHeight, Flags uint32
		}
		if !s.hasDecoder {
			return []any{[]decCap{}}, nil
		}
		return []any{[]decCap{{CodecID: 1, MaxWidth: 3840, MaxHeight: 2160}}}, nil
	case "EncQueryCaps":
		type encCap struct {
			CodecID, MaxWidth, MaxHeight, MinWidth, MinHeight, WidthAlign, HeightAlign, MaxBitrate, MaxFPS, Flags uint32
		}
		if !s.hasEncoder {
			return []any{[]encCap{}}, nil
		}
		return []any{[]encCap{{
			CodecID: 1, MaxWidth: 3840, MaxHeight: 2160,
			MinWidth: 128, MinHeight: 128, WidthAlign: 16, HeightAlign: 16,
			MaxBitrate: 50_000_000, MaxFPS: 60, Flags: 3,
		}}}, nil
	case "AttachAhbProducer":
		return []any{uint64(77)}, nil
	case "AttachAhbConsumer":
		return []any{uint64(88)}, nil
	case "LeaseFrame":
		frameHandle, _ := body[0].(uint32)
		bufID := uint64(1)
		if frameHandle > 0xC0000000 {
			bufID = uint64(frameHandle - 0xC0000000)
		}
		return []any{uint64(1), bufID, uint64(1)}, nil
	case "Create", "Flush", "Destroy", "ReleaseCapture",
		"EncCreate", "EncRegisterOutputSlot", "EncRegisterCaptureSlot",
		"EncSetParams", "EncFlush", "EncDestroy":
		return nil, nil
	case "QueueCapture":
		capIdx, _ := body[0].(uint32)
		s.mu.Lock()
		s.pendingCap[conn] = capIdx
		s.mu.Unlock()
		return nil, nil
	case "QueueInput":
		bufIdx, _ := body[0].(uint32)
		ptsUs, _ := body[4].(int64)
		s.mu.Lock()
		capIdx, hasCap := s.pendingCap[conn]
		if hasCap {
			delete(s.pendingCap, conn)
		}
		s.mu.Unlock()
		s.emitDecOutput(conn, bufIdx, ptsUs, capIdx, hasCap)
		return nil, nil
	case "Drain", "EncDrain":
		_ = conn.Emit(dbus.ObjectPath("/dev/asl/Codec"), "dev.asl.Codec1", "Eos")
		return nil, nil
	case "EncQueueCapture":
		capIdx, _ := body[0].(uint32)
		s.mu.Lock()
		s.pendingEncCap[conn] = capIdx
		s.mu.Unlock()
		return nil, nil
	case "EncQueueInput":
		bufIdx, _ := body[0].(uint32)
		ptsUs, _ := body[8].(int64)
		s.mu.Lock()
		s.encInputs++
		s.lastEncKind, _ = body[1].(uint32)
		s.lastEncPeerChannel, _ = body[10].(uint64)
		s.lastEncPoolID, _ = body[11].(uint64)
		s.lastEncBufID, _ = body[12].(uint64)
		s.lastEncGeneration, _ = body[13].(uint64)
		capIdx, hasCap := s.pendingEncCap[conn]
		if hasCap {
			delete(s.pendingEncCap, conn)
		}
		s.mu.Unlock()
		s.emitEncOutput(conn, bufIdx, ptsUs, capIdx, hasCap)
		return nil, nil
	default:
		return nil, dbusmock.ErrnoError(unix.ENOSYS, "unknown "+member)
	}
}

func (s *mockVideoServer) emitDecOutput(conn *dbusmock.Conn, bufIdx uint32, ptsUs int64, capIdx uint32, hasCap bool) {
	const path = dbus.ObjectPath("/dev/asl/Codec")
	const iface = "dev.asl.Codec1"
	_ = conn.Emit(path, iface, "InputDone", bufIdx, int32(0))
	_ = conn.Emit(
		path, iface, "SourceChange",
		uint32(1280), uint32(720),
		uint32(0), uint32(0), uint32(1280), uint32(720),
		uint32(0x3231564e), uint32(0), uint32(0), uint32(0), uint32(6),
	)
	if !hasCap {
		return
	}
	dims := struct{ W, H, SY, SUV, UVOff uint32 }{1280, 720, 1280, 1280, 1280 * 720}
	crop := struct{ L, T, W, H uint32 }{0, 0, 1280, 720}
	color := struct{ Std, Xfer, Range uint32 }{0, 0, 0}
	ahb := struct{ Pool, Buf, Gen uint64 }{1, uint64(capIdx + 1), 1}
	var fence []dbus.UnixFD
	if capIdx == 1 {
		if efd, err := unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK); err == nil {
			defer func() { _ = unix.Close(efd) }()
			fence = []dbus.UnixFD{dbus.UnixFD(efd)}
		}
	}
	_ = conn.Emit(
		path, iface, "OutputReady",
		capIdx, uint32(0xC0000001+capIdx), uint32(0x3231564e), ptsUs, uint32(0),
		dims, crop, color, ahb, fence,
	)
}

func (s *mockVideoServer) emitEncOutput(conn *dbusmock.Conn, bufIdx uint32, ptsUs int64, capIdx uint32, hasCap bool) {
	const path = dbus.ObjectPath("/dev/asl/Codec")
	const iface = "dev.asl.Codec1"
	_ = conn.Emit(path, iface, "EncInputDone", bufIdx, int32(0), []dbus.UnixFD{})
	if hasCap {
		_ = conn.Emit(path, iface, "EncOutputReady", capIdx, uint32(64), uint32(1), ptsUs)
	}
}

func TestV4L2DeviceDecodeAndExportLifecycle(t *testing.T) {
	srv := startMockKumquatServerWithCaps(t, true, false)
	startMockKmsServer(t, filepath.Join(filepath.Dir(srv.sockPath), "kms"))
	codecSock := filepath.Join(dbusmock.ShortTempDir(t), "video")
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
	wantDri := mountspec.OptMountPath + "/codec/lib/dri"
	if got := envValue(env, "LIBVA_DRIVERS_PATH"); got != wantDri {
		t.Fatalf("LIBVA_DRIVERS_PATH = %q, want %q", got, wantDri)
	}

	assertV4L2DeviceNode(t, r, root, "/dev/video32", 32, ":m2m:")
	assertV4L2DeviceNode(t, r, root, "/dev/video33", 33, ":m2m:")

	vfsObj := r.Kernel.VFS()
	devPop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/video32")}
	vfd, err := vfsObj.OpenAt(ctx, r.RootCreds, devPop, &vfs.OpenOptions{Flags: linux.O_RDWR | linux.O_NONBLOCK})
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
		sfs, err := vfsObj.StatFSAt(ctx, r.RootCreds, &vfs.PathOperation{
			Root:               root,
			Start:              root,
			Path:               fspath.Parse(sysPath),
			FollowFinalSymlink: true,
		})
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
	if err := invokeV4L2DQBufNonBlock(t, task, vfd, mem, testAddr(argOff)); !linuxerr.Equals(linuxerr.EPIPE, err) {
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
	if err := invokeV4L2DQBufNonBlock(t, task, fd, mem, testAddr(argOff)); err != nil {
		t.Fatalf("DQBUF(%d) failed: %v", bufType, err)
	}
}

func invokeV4L2DQBufNonBlock(t *testing.T, task *kernel.Task, fd *vfs.FileDescription, mem *usermem.BytesIO, addr hostarch.Addr) error {
	t.Helper()
	var args arch.SyscallArguments
	args[1].Value = testV4L2DQBuf
	args[2].Value = uintptr(addr)
	deadline := time.Now().Add(2 * time.Second)
	for {
		_, err := fd.Ioctl(task, mem, 0, args)
		if !linuxerr.Equals(linuxerr.EAGAIN, err) && !linuxerr.Equals(linuxerr.ErrWouldBlock, err) {
			return err
		}
		if time.Now().After(deadline) {
			return err
		}
		e, ch := waiter.NewChannelEntry(waiter.ReadableEvents | waiter.WritableEvents | waiter.EventErr)
		fd.EventRegister(&e)
		select {
		case <-ch:
		case <-time.After(10 * time.Millisecond):
		}
		fd.EventUnregister(&e)
	}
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
