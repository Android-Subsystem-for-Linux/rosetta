//go:build linux || android

package boot

import (
	stdcontext "context"
	"encoding/binary"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type mockCameraServer struct {
	sockPath string

	mu            sync.Mutex
	lastStartMode uint32
	leases        int
}

func startMockCameraServer(t *testing.T, sockPath string) *mockCameraServer {
	t.Helper()
	s := &mockCameraServer{sockPath: sockPath}
	startSeqpacketMockServer(t, sockPath, s.serveConn)
	return s
}

func (s *mockCameraServer) serveConn(fd int) {
	buf := make([]byte, 4096)
	oob := make([]byte, unix.CmsgSpace(4*4))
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
		case 0x0601: // CAM_CMD_LIST_CAMERAS
			var resp [232]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3601)
			binary.LittleEndian.PutUint32(resp[4:8], seq)
			binary.LittleEndian.PutUint32(resp[8:12], 1)
			entry := resp[16:]
			binary.LittleEndian.PutUint32(entry[8:12], 90)
			binary.LittleEndian.PutUint32(entry[12:16], 1920)
			binary.LittleEndian.PutUint32(entry[16:20], 1080)
			binary.LittleEndian.PutUint32(entry[20:24], 320)
			binary.LittleEndian.PutUint32(entry[24:28], 240)
			binary.LittleEndian.PutUint32(entry[28:32], 1)
			binary.LittleEndian.PutUint32(entry[32:36], 1) // HW_ZERO_COPY
			copy(entry[40:72], "ASL Rear Camera")
			binary.LittleEndian.PutUint32(entry[72:76], 640)
			binary.LittleEndian.PutUint32(entry[76:80], 480)
			binary.LittleEndian.PutUint32(entry[80:84], 30)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x0602: // CAM_CMD_ATTACH_AHB_CONSUMER
			var resp [24]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3602)
			binary.LittleEndian.PutUint32(resp[4:8], seq)
			binary.LittleEndian.PutUint64(resp[16:24], 55)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x0603: // CAM_CMD_START_STREAM
			if n >= 16 {
				s.mu.Lock()
				s.lastStartMode = binary.LittleEndian.Uint32(buf[12:16])
				s.mu.Unlock()
			}
			sendMockCamOK(fd, seq)
		case 0x0604, 0x0607: // REGISTER_SLOT, STOP_STREAM
			sendMockCamOK(fd, seq)
		case 0x0605: // CAM_CMD_QUEUE_SLOT
			var ev [80]byte
			binary.LittleEndian.PutUint32(ev[0:4], 0x4601)
			binary.LittleEndian.PutUint32(ev[8:12], binary.LittleEndian.Uint32(buf[8:12]))
			binary.LittleEndian.PutUint32(ev[12:16], 640*480*3/2)
			binary.LittleEndian.PutUint32(ev[16:20], 640)
			binary.LittleEndian.PutUint32(ev[20:24], 480)
			binary.LittleEndian.PutUint32(ev[24:28], 640)
			binary.LittleEndian.PutUint32(ev[28:32], 640)
			binary.LittleEndian.PutUint32(ev[32:36], 640*480)
			binary.LittleEndian.PutUint32(ev[36:40], 1)
			binary.LittleEndian.PutUint64(ev[40:48], 1_000_000_000)
			binary.LittleEndian.PutUint64(ev[48:56], 100)
			binary.LittleEndian.PutUint64(ev[56:64], 200)
			binary.LittleEndian.PutUint64(ev[64:72], 1)
			_ = unix.Sendmsg(fd, ev[:], nil, nil, 0)
		case 0x0606: // CAM_CMD_LEASE_SLOT
			s.mu.Lock()
			s.leases++
			s.mu.Unlock()
			var resp [48]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3606)
			binary.LittleEndian.PutUint32(resp[4:8], seq)
			binary.LittleEndian.PutUint64(resp[16:24], 100)
			binary.LittleEndian.PutUint64(resp[24:32], 200)
			binary.LittleEndian.PutUint64(resp[32:40], 1)
			binary.LittleEndian.PutUint32(resp[40:44], 640)
			binary.LittleEndian.PutUint32(resp[44:48], 480)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		}
	}
}

func sendMockCamOK(fd int, seq uint32) {
	var resp [16]byte
	binary.LittleEndian.PutUint32(resp[0:4], 0x3600)
	binary.LittleEndian.PutUint32(resp[4:8], seq)
	_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
}

func TestV4L2HeadlessCodecAndCameraNodes(t *testing.T) {
	codecSock := filepath.Join(t.TempDir(), "video")
	camSock := filepath.Join(t.TempDir(), "camera")
	vidSrv := startMockVideoServer(t, codecSock, true, true)
	camSrv := startMockCameraServer(t, camSock)

	r, _, root, task := stageTestRuntime(
		t,
		"v4l2-headless",
		map[string]string{
			"dev.asl.codec.socket":  codecSock,
			"dev.asl.camera.socket": camSock,
		},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)

	// Headless container without virtgpu must NOT inject LIBVA_* env vars.
	env, err := r.applyGraphicsEnv([]string{"FOO=1"})
	if err != nil {
		t.Fatalf("applyGraphicsEnv: %v", err)
	}
	if envValue(env, "LIBVA_DRIVER_NAME") != "" || envValue(env, "LIBVA_DRIVERS_PATH") != "" {
		t.Fatalf("headless container unexpectedly injected LIBVA_*: %v", env)
	}

	assertV4L2DeviceNode(t, r, root, "/dev/video0", 0, ":capture:")
	assertV4L2DeviceNode(t, r, root, "/dev/video32", 32, ":m2m:")
	assertV4L2DeviceNode(t, r, root, "/dev/video33", 33, ":m2m:")

	runCameraToEncoderZeroCopy(t, r, root, task, camSrv, vidSrv)
}

func runCameraToEncoderZeroCopy(
	t *testing.T,
	r *Runtime,
	root vfs.VirtualDentry,
	task *kernel.Task,
	camSrv *mockCameraServer,
	vidSrv *mockVideoServer,
) {
	t.Helper()
	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	camFD, camExpNum, camExpFile := openCameraAndExportHWFrame(t, r, root, task, mem)
	defer camFD.DecRef(task)
	defer camExpFile.DecRef(task)

	encodeExportedCameraFrame(t, r, root, task, mem, camExpNum)

	camSrv.mu.Lock()
	startMode, leases := camSrv.lastStartMode, camSrv.leases
	camSrv.mu.Unlock()
	if startMode != 1 || leases == 0 {
		t.Fatalf("camera startMode=%d leases=%d, want HW_AHB(1) and >=1 lease", startMode, leases)
	}
	vidSrv.mu.Lock()
	kind, peerCh, poolID, bufID, gen := vidSrv.lastEncKind, vidSrv.lastEncPeerChannel, vidSrv.lastEncPoolID, vidSrv.lastEncBufID, vidSrv.lastEncGeneration
	vidSrv.mu.Unlock()
	if kind != 2 || peerCh != 77 || poolID != 100 || bufID != 200 || gen != 1 {
		t.Fatalf("encoder AHB input = (kind=%d peerCh=%d pool=%d buf=%d gen=%d), want (2, 77, 100, 200, 1)", kind, peerCh, poolID, bufID, gen)
	}
}

func openCameraAndExportHWFrame(
	t *testing.T,
	r *Runtime,
	root vfs.VirtualDentry,
	task *kernel.Task,
	mem *usermem.BytesIO,
) (*vfs.FileDescription, int32, *vfs.FileDescription) {
	t.Helper()
	camFD, err := r.Kernel.VFS().OpenAt(task, r.TaskCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/dev/video0"),
	}, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open /dev/video0: %v", err)
	}
	buf := mem.Bytes
	const argOff = 64

	// REQBUFS -> pre-STREAMON EXPBUF -> STREAMON (HW_AHB) -> QBUF -> DQBUF.
	clear(buf[argOff : argOff+20])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 2)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 1) // CAPTURE
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 1)
	invokeIoctl(t, task, camFD, mem, testV4L2ReqBufs, testAddr(argOff))

	camExpNum := exportV4L2Buf(t, task, camFD, mem, argOff, 1, 0)
	camExpFile := task.GetFile(camExpNum)
	if camExpFile == nil {
		camFD.DecRef(task)
		t.Fatalf("camera exported dmabuf fd %d missing", camExpNum)
	}

	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1)
	invokeIoctl(t, task, camFD, mem, testV4L2StreamOn, testAddr(argOff))

	clear(buf[argOff : argOff+88])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 1)
	binary.LittleEndian.PutUint32(buf[argOff+60:argOff+64], 1)
	invokeIoctl(t, task, camFD, mem, testV4L2QBuf, testAddr(argOff))

	clear(buf[argOff : argOff+88])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 1)
	invokeIoctl(t, task, camFD, mem, testV4L2DQBuf, testAddr(argOff))
	return camFD, camExpNum, camExpFile
}

func encodeExportedCameraFrame(
	t *testing.T,
	r *Runtime,
	root vfs.VirtualDentry,
	task *kernel.Task,
	mem *usermem.BytesIO,
	camExpNum int32,
) {
	t.Helper()
	encFD, err := r.Kernel.VFS().OpenAt(task, r.TaskCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/dev/video33"),
	}, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open /dev/video33: %v", err)
	}
	defer encFD.DecRef(task)

	buf := mem.Bytes
	const argOff = 64
	const planeOff = 512

	clear(buf[argOff : argOff+208])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 10)
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], 640)
	binary.LittleEndian.PutUint32(buf[argOff+12:argOff+16], 480)
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 0x3231564e) // NV12
	invokeIoctl(t, task, encFD, mem, testV4L2SFmt, testAddr(argOff))

	for _, cfg := range [][2]uint32{{10, 4}, {9, 1}} {
		clear(buf[argOff : argOff+20])
		binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 2)
		binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], cfg[0])
		binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], cfg[1])
		invokeIoctl(t, task, encFD, mem, testV4L2ReqBufs, testAddr(argOff))
		binary.LittleEndian.PutUint32(buf[argOff:argOff+4], cfg[0])
		invokeIoctl(t, task, encFD, mem, testV4L2StreamOn, testAddr(argOff))
	}

	queueMplaneBuf(t, task, encFD, mem, argOff, planeOff, 0, 9, 1, 0, 0)
	clear(buf[argOff : argOff+88])
	clear(buf[planeOff : planeOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 10)
	binary.LittleEndian.PutUint32(buf[argOff+60:argOff+64], 4) // DMABUF
	binary.LittleEndian.PutUint64(buf[argOff+64:argOff+72], uint64(testAddr(planeOff)))
	binary.LittleEndian.PutUint32(buf[argOff+72:argOff+76], 1)
	binary.LittleEndian.PutUint32(buf[planeOff:planeOff+4], 640*480*3/2)
	binary.LittleEndian.PutUint32(buf[planeOff+8:planeOff+12], uint32(camExpNum))
	invokeIoctl(t, task, encFD, mem, testV4L2QBuf, testAddr(argOff))

	dequeueMplaneBuf(t, task, encFD, mem, argOff, planeOff, 10)
	dequeueMplaneBuf(t, task, encFD, mem, argOff, planeOff, 9)
}

func TestV4L2EmptyCodecProbeAndSingletonSelfHeal(t *testing.T) {
	// Part A: host exposes 0 decoders & 0 encoders -> boots silently with no
	// /dev/video32 or /dev/video33 and no LIBVA_* env even with virtgpu.
	gpuSrv := startMockKumquatServerWithCaps(t, true, false)
	emptySock := filepath.Join(t.TempDir(), "empty-video")
	startMockVideoServer(t, emptySock, false, false)

	r, ctx, root, _ := stageTestRuntime(
		t,
		"v4l2-empty",
		map[string]string{
			"dev.asl.virtgpu.socket": gpuSrv.sockPath,
			"dev.asl.codec.socket":   emptySock,
		},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)
	if r.codecActive {
		t.Fatal("expected codecActive == false when host exposes 0 codecs")
	}
	for _, devPath := range []string{"/dev/video32", "/dev/video33"} {
		if _, err := r.Kernel.VFS().StatAt(ctx, r.RootCreds, &vfs.PathOperation{
			Root: root, Start: root, Path: fspath.Parse(devPath),
		}, &vfs.StatOptions{}); err == nil {
			t.Fatalf("expected %s to be absent when host has 0 codecs", devPath)
		}
	}
	env, err := r.applyGraphicsEnv([]string{"FOO=1"})
	if err != nil {
		t.Fatalf("applyGraphicsEnv: %v", err)
	}
	if envValue(env, "LIBVA_DRIVER_NAME") != "" {
		t.Fatalf("unexpected LIBVA_DRIVER_NAME when codecActive is false: %v", env)
	}

	// Part B: EnsureSingleton spawns a missing codec socket on demand during boot.
	lazySock := filepath.Join(t.TempDir(), "lazy-video")
	var woken atomic.Int32
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version:     "1.0.2",
		Root:        &specs.Root{Path: rootfs},
		Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{"dev.asl.codec.socket": lazySock},
		Mounts:      []specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
	}
	rHeal, err := NewWithOptions(
		bootProbePlatform{},
		spec,
		1,
		nil,
		assets.New(nil),
		t.TempDir(),
		Sources{Root: []decorfs.MountOptions{{Source: rootfs}}},
		RuntimeOptions{
			EnsureSingleton: func(_ stdcontext.Context, tradeKey string) error {
				if tradeKey != SingletonTradeCodec {
					t.Errorf("EnsureSingleton tradeKey = %q, want %q", tradeKey, SingletonTradeCodec)
				}
				woken.Add(1)
				startMockVideoServer(t, lazySock, true, true)
				return nil
			},
		},
	)
	if err != nil {
		t.Fatalf("NewWithOptions self-heal: %v", err)
	}
	t.Cleanup(rHeal.Close)
	if woken.Load() != 1 || !rHeal.codecActive || len(rHeal.v4l2Nodes) != 2 {
		t.Fatalf("self-heal woken=%d codecActive=%v nodes=%d", woken.Load(), rHeal.codecActive, len(rHeal.v4l2Nodes))
	}
}

func TestCheckpointAndRestoreRejectCodecAndCamera(t *testing.T) {
	// Checkpoint rejection for both codec and camera runtimes.
	for _, tc := range []struct {
		name        string
		annotations map[string]string
	}{
		{name: "codec-socket", annotations: map[string]string{"dev.asl.codec.socket": filepath.Join(t.TempDir(), "v")}},
		{name: "camera-socket", annotations: map[string]string{"dev.asl.camera.socket": filepath.Join(t.TempDir(), "c")}},
		{name: "codec-flag", annotations: map[string]string{"dev.asl.codec": "true"}},
		{name: "camera-flag", annotations: map[string]string{"dev.asl.camera": "true"}},
	} {
		t.Run("checkpoint/"+tc.name, func(t *testing.T) {
			r, _, _, _ := stageTestRuntime(t, "ckpt-"+tc.name, tc.annotations, nil, nil)
			r.mu.Lock()
			r.started = true
			r.mu.Unlock()
			defer func() {
				r.mu.Lock()
				r.started = false
				r.mu.Unlock()
			}()
			if err := r.Checkpoint(nil, nil, nil, true); err == nil {
				t.Fatalf("Checkpoint with %v must fail", tc.annotations)
			}
		})
	}

	// Restore rejection for both codec and camera annotations/sockets.
	for _, tc := range []struct {
		name        string
		annotations map[string]string
	}{
		{name: "codec-flag", annotations: map[string]string{"dev.asl.codec": "true"}},
		{name: "codec-socket", annotations: map[string]string{"dev.asl.codec.socket": "/tmp/video"}},
		{name: "camera-flag", annotations: map[string]string{"dev.asl.camera": "true"}},
		{name: "camera-socket", annotations: map[string]string{"dev.asl.camera.socket": "/tmp/camera"}},
	} {
		t.Run("restore/"+tc.name, func(t *testing.T) {
			rootfs := t.TempDir()
			spec := &specs.Spec{
				Version:     "1.0.2",
				Root:        &specs.Root{Path: rootfs},
				Process:     &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
				Annotations: tc.annotations,
			}
			sources := Sources{Root: []decorfs.MountOptions{{Source: rootfs}}}
			fp, err := mountFingerprint(spec, sources)
			if err != nil {
				t.Fatal(err)
			}
			memFile, err := newMemoryFile()
			if err != nil {
				t.Fatal(err)
			}
			img := &Image{Metadata: map[string]string{metadataMounts: fp}}
			if _, err := Restore(bootProbePlatform{}, spec, memFile, assets.New(nil), t.TempDir(), sources, img, [3]int{0, 1, 2}); err == nil {
				t.Fatalf("Restore with %v must fail", tc.annotations)
			}
		})
	}
}
