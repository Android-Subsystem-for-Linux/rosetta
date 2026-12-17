//go:build linux || android

package boot

import (
	"encoding/binary"
	"path/filepath"
	"sync"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	testV4L2QueryCap       = 0x80685600
	testV4L2EnumFmt        = 0xc0405602
	testV4L2GFmt           = 0xc0d05604
	testV4L2SFmt           = 0xc0d05605
	testV4L2ReqBufs        = 0xc0145608
	testV4L2QueryBuf       = 0xc0585609
	testV4L2QBuf           = 0xc058560f
	testV4L2ExpBuf         = 0xc0405610
	testV4L2DQBuf          = 0xc0585611
	testV4L2StreamOn       = 0x40045612
	testV4L2StreamOff      = 0x40045613
	testV4L2GCtrl          = 0xc008561b
	testV4L2SubscribeEvent = 0x4020565a
	testV4L2DQEvent        = 0x80885659
	testV4L2GSelection     = 0xc040565e
	testV4L2DecoderCmd     = 0xc0485660
	testDmaBufExportSync   = 0xc0086202
)

type mockVideoServer struct {
	sockPath string
	listenFD int
	wg       sync.WaitGroup
}

func startMockVideoServer(t *testing.T, sockPath string) *mockVideoServer {
	t.Helper()
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("video socket: %v", err)
	}
	if err := unix.Bind(fd, &unix.SockaddrUnix{Name: sockPath}); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("video bind(%s): %v", sockPath, err)
	}
	if err := unix.Listen(fd, 4); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("video listen: %v", err)
	}
	s := &mockVideoServer{sockPath: sockPath, listenFD: fd}
	s.wg.Add(1)
	go s.acceptLoop()
	t.Cleanup(func() {
		_ = unix.Shutdown(s.listenFD, unix.SHUT_RDWR)
		_ = unix.Close(s.listenFD)
		s.wg.Wait()
	})
	return s
}

func (s *mockVideoServer) acceptLoop() {
	defer s.wg.Done()
	for {
		cfd, _, err := unix.Accept4(s.listenFD, unix.SOCK_CLOEXEC)
		if err != nil {
			return
		}
		s.wg.Add(1)
		go func(fd int) {
			defer s.wg.Done()
			defer func() { _ = unix.Close(fd) }()
			s.serveConn(fd)
		}(cfd)
	}
}

func (s *mockVideoServer) serveConn(fd int) {
	buf := make([]byte, 4096)
	oob := make([]byte, unix.CmsgSpace(4*4))
	var pendingCap uint32
	hasCap := false
	for {
		n, oobn, _, _, err := unix.Recvmsg(fd, buf, oob, unix.MSG_CMSG_CLOEXEC)
		if err != nil || n < 8 {
			return
		}
		if oobn > 0 {
			if cmsgs, cerr := unix.ParseSocketControlMessage(oob[:oobn]); cerr == nil {
				for _, cm := range cmsgs {
					if rfds, rerr := unix.ParseUnixRights(&cm); rerr == nil {
						for _, rfd := range rfds {
							_ = unix.Close(rfd)
						}
					}
				}
			}
		}
		op := binary.LittleEndian.Uint32(buf[0:4])
		seq := binary.LittleEndian.Uint32(buf[4:8])
		switch op {
		case 0x0501: // QUERY_CAPS
			var resp [32]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3501)
			binary.LittleEndian.PutUint32(resp[4:8], seq)
			binary.LittleEndian.PutUint32(resp[8:12], 1)
			binary.LittleEndian.PutUint32(resp[16:20], 1) // H264
			binary.LittleEndian.PutUint32(resp[20:24], 3840)
			binary.LittleEndian.PutUint32(resp[24:28], 2160)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x0502, 0x0506, 0x0509: // CREATE, FLUSH, DESTROY
			var resp [16]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3500)
			binary.LittleEndian.PutUint32(resp[4:8], seq)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x0503: // QUEUE_INPUT -> emit INPUT_DONE + SOURCE_CHANGE (+ OUTPUT_READY if cap queued)
			bufIdx := binary.LittleEndian.Uint32(buf[8:12])
			ptsUs := int64(binary.LittleEndian.Uint64(buf[24:32]))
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

			if hasCap {
				sendMockOutputReady(fd, pendingCap, ptsUs, pendingCap == 1)
				hasCap = false
			}
		case 0x0504: // QUEUE_CAPTURE
			pendingCap = binary.LittleEndian.Uint32(buf[8:12])
			hasCap = true
		case 0x0507: // DRAIN -> OK + EOS
			var resp [16]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3500)
			binary.LittleEndian.PutUint32(resp[4:8], seq)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
			var eos [8]byte
			binary.LittleEndian.PutUint32(eos[0:4], 0x4504)
			_ = unix.Sendmsg(fd, eos[:], nil, nil, 0)
		}
	}
}

func sendMockOutputReady(fd int, capIndex uint32, ptsUs int64, withFence bool) {
	var out [84]byte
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
	srv.enableVideo = true
	videoSock := filepath.Join(filepath.Dir(srv.sockPath), "video")
	startMockVideoServer(t, videoSock)

	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version: "1.0.2",
		Root:    &specs.Root{Path: rootfs},
		Process: &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{
			"dev.asl.virtgpu.socket": srv.sockPath,
		},
		Mounts: []specs.Mount{
			{Destination: "/dev", Type: "tmpfs"},
		},
	}
	r, err := New(bootProbePlatform{}, spec, 1, nil, assets.New(nil), t.TempDir(), Sources{
		Root: []decorfs.MountOptions{{Source: rootfs}},
	})
	if err != nil {
		t.Fatalf("boot.New: %v", err)
	}
	defer r.Close()
	if err := r.Stage("v4l2-probe", bootProbeStdio(t)); err != nil {
		t.Fatalf("Stage: %v", err)
	}

	env, err := r.applyGraphicsEnv([]string{"FOO=1"})
	if err != nil {
		t.Fatalf("applyGraphicsEnv: %v", err)
	}
	if got := envValue(env, "LIBVA_DRIVER_NAME"); got != "asl" {
		t.Fatalf("LIBVA_DRIVER_NAME = %q, want asl", got)
	}
	if got := envValue(env, "LIBVA_DRIVERS_PATH"); got != guestGraphicsLibDir+"/dri" {
		t.Fatalf("LIBVA_DRIVERS_PATH = %q", got)
	}

	ctx := r.Kernel.SupervisorContext()
	vfsObj := r.Kernel.VFS()
	root := r.rootMount.Root(ctx)
	defer root.DecRef(ctx)
	task := newVirtgpuTestTask(t, r, ctx, root)

	devPop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/video0")}
	st, err := vfsObj.StatAt(ctx, r.RootCreds, devPop, &vfs.StatOptions{})
	if err != nil || st.Mode&linux.S_IFMT != linux.S_IFCHR || st.RdevMajor != 81 || st.RdevMinor != 0 {
		t.Fatalf("stat /dev/video0: st=%+v err=%v", st, err)
	}
	sysDev, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/class/video4linux/video0/dev")
	if err != nil || sysDev != "81:0\n" {
		t.Fatalf("/sys/class/video4linux/video0/dev = %q, err=%v", sysDev, err)
	}
	for _, sysPath := range []string{"/sys/class/video4linux/video0", "/sys/dev/char/81:0"} {
		sfs, err := vfsObj.StatFSAt(ctx, r.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(sysPath)})
		if err != nil || sfs.Type != linux.SYSFS_MAGIC {
			t.Fatalf("StatFSAt(%s) = %#x, %v; want SYSFS_MAGIC", sysPath, sfs.Type, err)
		}
	}

	vfd, err := vfsObj.OpenAt(ctx, r.RootCreds, devPop, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open /dev/video0: %v", err)
	}
	defer vfd.DecRef(ctx)

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	const argOff = 64
	const planeOff = 512

	// 1. QUERYCAP
	invokeIoctl(t, task, vfd, mem, testV4L2QueryCap, testAddr(argOff))
	if got := string(buf[argOff : argOff+9]); got != "asl_video" {
		t.Fatalf("driver = %q, want asl_video", got)
	}

	// 2. ENUM_FMT OUTPUT_MPLANE -> H264
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 10) // OUTPUT_MPLANE
	invokeIoctl(t, task, vfd, mem, testV4L2EnumFmt, testAddr(argOff))
	if got := binary.LittleEndian.Uint32(buf[argOff+44 : argOff+48]); got != 0x34363248 {
		t.Fatalf("enum fmt fourcc = %#x, want H264", got)
	}

	// 3. SUBSCRIBE_EVENT (SOURCE_CHANGE)
	clear(buf[argOff : argOff+32])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 5)
	invokeIoctl(t, task, vfd, mem, testV4L2SubscribeEvent, testAddr(argOff))

	// 4. REQBUFS OUTPUT_MPLANE (2) & CAPTURE_MPLANE (2)
	clear(buf[argOff : argOff+20])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 2)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 10)
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 1)
	invokeIoctl(t, task, vfd, mem, testV4L2ReqBufs, testAddr(argOff))

	clear(buf[argOff : argOff+20])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 2)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 9)
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 1)
	invokeIoctl(t, task, vfd, mem, testV4L2ReqBufs, testAddr(argOff))

	// 5. STREAMON OUTPUT + CAPTURE
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 10)
	invokeIoctl(t, task, vfd, mem, testV4L2StreamOn, testAddr(argOff))
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 9)
	invokeIoctl(t, task, vfd, mem, testV4L2StreamOn, testAddr(argOff))

	// 6. QBUF CAPTURE[0] then QBUF OUTPUT[0]
	clear(buf[argOff : argOff+88])
	clear(buf[planeOff : planeOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 9)
	binary.LittleEndian.PutUint32(buf[argOff+60:argOff+64], 1)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	invokeIoctl(t, task, vfd, mem, testV4L2QBuf, testAddr(argOff))

	clear(buf[argOff : argOff+88])
	clear(buf[planeOff : planeOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 10)
	binary.LittleEndian.PutUint64(buf[argOff+24:argOff+32], 1)
	binary.LittleEndian.PutUint64(buf[argOff+32:argOff+40], 250000)
	binary.LittleEndian.PutUint32(buf[argOff+60:argOff+64], 1)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	binary.LittleEndian.PutUint32(buf[planeOff:planeOff+4], 128)
	invokeIoctl(t, task, vfd, mem, testV4L2QBuf, testAddr(argOff))

	// 7. DQBUF OUTPUT + CAPTURE
	clear(buf[argOff : argOff+88])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 10)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	invokeIoctl(t, task, vfd, mem, testV4L2DQBuf, testAddr(argOff))

	clear(buf[argOff : argOff+88])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 9)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	invokeIoctl(t, task, vfd, mem, testV4L2DQBuf, testAddr(argOff))
	if tvSec := int64(binary.LittleEndian.Uint64(buf[argOff+24 : argOff+32])); tvSec != 1 {
		t.Fatalf("capture pts tv_sec = %d, want 1", tvSec)
	}

	// 8. DQEVENT (SOURCE_CHANGE) + G_CTRL(MIN_BUFFERS_FOR_CAPTURE == 6)
	if vfd.Readiness(waiter.EventPri)&waiter.EventPri == 0 {
		t.Fatalf("expected EPOLLPRI for SOURCE_CHANGE event")
	}
	clear(buf[argOff : argOff+136])
	invokeIoctl(t, task, vfd, mem, testV4L2DQEvent, testAddr(argOff))
	if evType := binary.LittleEndian.Uint32(buf[argOff : argOff+4]); evType != 5 {
		t.Fatalf("DQEVENT type = %d, want 5 (SOURCE_CHANGE)", evType)
	}
	clear(buf[argOff : argOff+8])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 0x00980927)
	invokeIoctl(t, task, vfd, mem, testV4L2GCtrl, testAddr(argOff))
	if minBufs := binary.LittleEndian.Uint32(buf[argOff+4 : argOff+8]); minBufs != 6 {
		t.Fatalf("MIN_BUFFERS_FOR_CAPTURE = %d, want 6", minBufs)
	}

	// 9. EXPBUF CAPTURE[0] -> cross-node PRIME import into /dev/dri/card0 + RESOURCE_INFO
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 9)
	binary.LittleEndian.PutUint32(buf[argOff+12:argOff+16], linux.O_CLOEXEC)
	invokeIoctl(t, task, vfd, mem, testV4L2ExpBuf, testAddr(argOff))
	expFDNum := int32(binary.LittleEndian.Uint32(buf[argOff+16 : argOff+20]))
	expFile := task.GetFile(expFDNum)
	if expFile == nil {
		t.Fatalf("exported dmabuf fd %d missing", expFDNum)
	}
	defer expFile.DecRef(task)

	cardFD, err := vfsObj.OpenAt(task, r.TaskCreds, &vfs.PathOperation{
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
	if gemHandle == 0 {
		t.Fatalf("PRIME_FD_TO_HANDLE on v4l2 dmabuf returned handle 0")
	}
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], gemHandle)
	invokeIoctl(t, task, cardFD, mem, testIocVirtgpuResInfo, testAddr(argOff))
	if resHandle := binary.LittleEndian.Uint32(buf[argOff+4 : argOff+8]); resHandle != 0xC0000001 {
		t.Fatalf("RESOURCE_INFO res_handle = %#x, want 0xC0000001", resHandle)
	}

	// 9b. Second frame on CAPTURE[1] with has_fence=1 (1-FD OUTPUT_READY) -> EXPBUF + EXPORT_SYNC_FILE
	clear(buf[argOff : argOff+88])
	clear(buf[planeOff : planeOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 9)
	binary.LittleEndian.PutUint32(buf[argOff+60:argOff+64], 1)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	invokeIoctl(t, task, vfd, mem, testV4L2QBuf, testAddr(argOff))

	clear(buf[argOff : argOff+88])
	clear(buf[planeOff : planeOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 10)
	binary.LittleEndian.PutUint64(buf[argOff+24:argOff+32], 2)
	binary.LittleEndian.PutUint32(buf[argOff+60:argOff+64], 1)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	binary.LittleEndian.PutUint32(buf[planeOff:planeOff+4], 128)
	invokeIoctl(t, task, vfd, mem, testV4L2QBuf, testAddr(argOff))

	clear(buf[argOff : argOff+88])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 10)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	invokeIoctl(t, task, vfd, mem, testV4L2DQBuf, testAddr(argOff))

	clear(buf[argOff : argOff+88])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 9)
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	invokeIoctl(t, task, vfd, mem, testV4L2DQBuf, testAddr(argOff))

	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 9)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 1)
	binary.LittleEndian.PutUint32(buf[argOff+12:argOff+16], linux.O_CLOEXEC)
	invokeIoctl(t, task, vfd, mem, testV4L2ExpBuf, testAddr(argOff))
	expFD1Num := int32(binary.LittleEndian.Uint32(buf[argOff+16 : argOff+20]))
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

	// 10. DECODER_CMD(STOP) -> EOS -> DQBUF returns EPIPE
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
