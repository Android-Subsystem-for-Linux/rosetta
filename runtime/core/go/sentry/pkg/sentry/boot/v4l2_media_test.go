//go:build linux || android

package boot

import (
	stdcontext "context"
	"encoding/binary"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/dbusmock"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs"
	"github.com/godbus/dbus/v5"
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
	dbusmock.Start(t, sockPath, s.handleDbus)
	return s
}

func (s *mockCameraServer) handleDbus(conn *dbusmock.Conn, _, member string, body []any) ([]any, *dbus.Error) {
	switch member {
	case "ListCameras":
		devs := []struct {
			CameraIndex       uint32
			Facing            uint32
			SensorOrientation uint32
			MaxWidth          uint32
			MaxHeight         uint32
			MinWidth          uint32
			MinHeight         uint32
			Flags             uint32
			Name              string
			Sizes             []struct {
				Width  uint32
				Height uint32
				MaxFPS uint32
			}
		}{{
			CameraIndex:       0,
			Facing:            0,
			SensorOrientation: 90,
			MaxWidth:          1920,
			MaxHeight:         1080,
			MinWidth:          320,
			MinHeight:         240,
			Flags:             1, // HW_ZERO_COPY
			Name:              "ASL Rear Camera",
			Sizes: []struct {
				Width  uint32
				Height uint32
				MaxFPS uint32
			}{{Width: 640, Height: 480, MaxFPS: 30}},
		}}
		return []any{devs}, nil
	case "AttachAhbConsumer":
		return []any{uint64(55)}, nil
	case "StartStream":
		if len(body) >= 2 {
			if mode, ok := body[1].(uint32); ok {
				s.mu.Lock()
				s.lastStartMode = mode
				s.mu.Unlock()
			}
		}
		return nil, nil
	case "RegisterSlot", "StopStream":
		return nil, nil
	case "QueueSlot":
		slotIdx, _ := body[0].(uint32)
		_ = conn.Emit(
			dbus.ObjectPath("/dev/asl/Camera"),
			"dev.asl.Camera1",
			"FrameReady",
			slotIdx,
			uint32(640*480*3/2),
			uint32(640),
			uint32(480),
			uint32(640),
			uint32(640),
			uint32(640*480),
			uint32(1),
			int64(1_000_000_000),
			uint64(100),
			uint64(200),
			uint64(1),
			[]dbus.UnixFD{},
		)
		return nil, nil
	case "LeaseSlot":
		s.mu.Lock()
		s.leases++
		s.mu.Unlock()
		return []any{uint64(100), uint64(200), uint64(1), uint32(640), uint32(480)}, nil
	default:
		return nil, dbusmock.ErrnoError(unix.ENOSYS, "unknown "+member)
	}
}

func TestV4L2HeadlessCodecAndCameraNodes(t *testing.T) {
	codecSock := filepath.Join(dbusmock.ShortTempDir(t), "video")
	camSock := filepath.Join(dbusmock.ShortTempDir(t), "camera")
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
	}, &vfs.OpenOptions{Flags: linux.O_RDWR | linux.O_NONBLOCK})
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
	if err := invokeV4L2DQBufNonBlock(t, task, camFD, mem, testAddr(argOff)); err != nil {
		t.Fatalf("camera DQBUF failed: %v", err)
	}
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
	}, &vfs.OpenOptions{Flags: linux.O_RDWR | linux.O_NONBLOCK})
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
	emptySock := filepath.Join(dbusmock.ShortTempDir(t), "empty-video")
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
	if r.devices.codecActive {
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
	lazySock := filepath.Join(dbusmock.ShortTempDir(t), "lazy-video")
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
	if woken.Load() != 1 || !rHeal.devices.codecActive || len(rHeal.devices.v4l2Nodes) != 2 {
		t.Fatalf("self-heal woken=%d codecActive=%v nodes=%d", woken.Load(), rHeal.devices.codecActive, len(rHeal.devices.v4l2Nodes))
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
