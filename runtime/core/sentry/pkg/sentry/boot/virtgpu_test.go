//go:build linux || android

package boot

import (
	"bytes"
	"encoding/binary"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/kernel/sched"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	testIocVersion              = 0xc0406400
	testIocGemClose             = 0x40086409
	testIocGetCap               = 0xc010640c
	testIocPrimeHandleToFD      = 0xc00c642d
	testIocPrimeFDToHandle      = 0xc00c642e
	testIocVirtgpuMap           = 0xc0106441
	testIocVirtgpuExecbuf       = 0xc0406442
	testIocVirtgpuGetParam      = 0xc0106443
	testIocVirtgpuResCreate     = 0xc0386444
	testIocVirtgpuResInfo       = 0xc0106445
	testIocVirtgpuXferFrom      = 0x402c6446
	testIocVirtgpuXferTo        = 0x402c6447
	testIocVirtgpuWait          = 0xc0086448
	testIocVirtgpuGetCaps       = 0xc0186449
	testIocVirtgpuResCreateBlob = 0xc030644a
	testIocVirtgpuCtxInit       = 0xc010644b
	testIocDmabufSync           = 0x40086200
	testIocDmabufExportSync     = 0xc0086202
	testIocDmabufImportSync     = 0x40086203
	testIocSyncMerge            = 0xc0303e03
	testIocSyncFileInfo         = 0xc0383e04
)

// testAddr returns a non-zero offset into a usermem.BytesIO buffer.
func testAddr(off int) hostarch.Addr { return hostarch.Addr(off) }

type mockKumquatServer struct {
	sockPath string
	listenFD int

	mu             sync.Mutex
	enableVulkan   bool
	enableZink     bool
	enableVideo    bool
	nextID         uint32
	memfds         map[uint32]int
	syncobjs       map[uint32]*mockSyncobj
	pendingFences  []int
	xferDone       chan struct{}
	attachDone     chan uint32
	lastSubmitCmd  []byte
	detachedResIDs []uint32
	wg             sync.WaitGroup
}

type mockSyncobj struct {
	carrierFD  int
	notifyFD   int
	page       []byte
	lastPoint  uint64
	lastFence  int
	signalChan chan uint64
}

func startMockKumquatServer(t *testing.T) *mockKumquatServer {
	return startMockKumquatServerWithVulkan(t, false)
}

func startMockKumquatServerWithVulkan(t *testing.T, enableVulkan bool) *mockKumquatServer {
	return startMockKumquatServerWithCaps(t, enableVulkan, false)
}

func startMockKumquatServerWithCaps(t *testing.T, enableVulkan, enableZink bool) *mockKumquatServer {
	t.Helper()
	sockPath := filepath.Join(t.TempDir(), "gpu")
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("socket(AF_UNIX, SOCK_SEQPACKET): %v", err)
	}
	if err := unix.Bind(fd, &unix.SockaddrUnix{Name: sockPath}); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("bind(%s): %v", sockPath, err)
	}
	if err := unix.Listen(fd, 4); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("listen: %v", err)
	}
	s := &mockKumquatServer{
		sockPath:     sockPath,
		listenFD:     fd,
		enableVulkan: enableVulkan,
		enableZink:   enableZink,
		nextID:       0x4000_0000,
		memfds:       make(map[uint32]int),
		syncobjs:     make(map[uint32]*mockSyncobj),
		xferDone:     make(chan struct{}, 8),
		attachDone:   make(chan uint32, 8),
	}
	s.wg.Add(1)
	go s.acceptLoop()
	t.Cleanup(func() {
		_ = unix.Shutdown(s.listenFD, unix.SHUT_RDWR)
		_ = unix.Close(s.listenFD)
		s.wg.Wait()
		s.mu.Lock()
		for _, mfd := range s.memfds {
			_ = unix.Close(mfd)
		}
		for _, so := range s.syncobjs {
			if so.page != nil {
				_ = unix.Munmap(so.page)
			}
			_ = unix.Close(so.carrierFD)
			_ = unix.Close(so.notifyFD)
			if so.lastFence >= 0 {
				_ = unix.Close(so.lastFence)
			}
		}
		for _, efd := range s.pendingFences {
			_ = unix.Close(efd)
		}
		s.mu.Unlock()
	})
	return s
}

func (s *mockKumquatServer) acceptLoop() {
	defer s.wg.Done()
	for {
		cfd, _, err := unix.Accept4(s.listenFD, unix.SOCK_CLOEXEC)
		if err != nil {
			return
		}
		s.wg.Add(1)
		go func(connFD int) {
			defer s.wg.Done()
			defer func() { _ = unix.Close(connFD) }()
			s.serveConn(connFD)
		}(cfd)
	}
}

func (s *mockKumquatServer) serveConn(fd int) {
	buf := make([]byte, 4096)
	oob := make([]byte, unix.CmsgSpace(4*4))
	for {
		n, oobn, _, _, err := unix.Recvmsg(fd, buf, oob, unix.MSG_CMSG_CLOEXEC)
		if err != nil || n == 0 {
			return
		}
		var rfds []int
		if oobn > 0 {
			if cmsgs, err := unix.ParseSocketControlMessage(oob[:oobn]); err == nil {
				for _, cm := range cmsgs {
					if fds, err := unix.ParseUnixRights(&cm); err == nil {
						rfds = append(rfds, fds...)
					}
				}
			}
		}
		if n < 8 {
			return
		}
		cmdType := binary.LittleEndian.Uint32(buf[0:4])
		switch cmdType {
		case 0x101: // GET_NUM_CAPSETS
			var resp [8]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3002)
			num := uint32(1)
			if s.enableVulkan {
				num = 2
			}
			binary.LittleEndian.PutUint32(resp[4:8], num)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x102: // GET_CAPSET_INFO
			idx := binary.LittleEndian.Uint32(buf[4:8])
			capID := uint32(8) // CAPSET_GFXSTREAM_GLES
			if s.enableVulkan && idx == 1 {
				capID = 3 // CAPSET_GFXSTREAM_VULKAN
			}
			var resp [24]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3003)
			binary.LittleEndian.PutUint32(resp[8:12], capID)
			binary.LittleEndian.PutUint32(resp[12:16], 0)
			binary.LittleEndian.PutUint32(resp[16:20], 16)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x103: // GET_CAPSET
			capID := binary.LittleEndian.Uint32(buf[8:12])
			var resp [24]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3004)
			binary.LittleEndian.PutUint32(resp[4:8], 16)
			if capID == 3 {
				binary.LittleEndian.PutUint32(resp[8:12], 0x87654321)
			} else {
				binary.LittleEndian.PutUint32(resp[8:12], 0x12345678)
			}
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x104: // RESOURCE_CREATE_BLOB
			size := binary.LittleEndian.Uint64(buf[32:40])
			blobID := binary.LittleEndian.Uint64(buf[24:32])
			mfd, err := unix.MemfdCreate("mock-kumquat-blob", unix.MFD_CLOEXEC)
			if err != nil {
				return
			}
			_ = unix.Ftruncate(mfd, int64(size))
			s.mu.Lock()
			resID := s.nextID
			s.nextID++
			s.memfds[resID] = mfd
			s.mu.Unlock()
			handleType := uint32(0x4) // MAGMA_GPU_HANDLE_TYPE_MEM_SHM (ring blob)
			if blobID != 0 {
				handleType = 0x2 // MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF
			}
			var resp [52]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3006)
			binary.LittleEndian.PutUint32(resp[8:12], resID)
			binary.LittleEndian.PutUint32(resp[12:16], handleType)
			_ = unix.Sendmsg(fd, resp[:], unix.UnixRights(mfd), nil, 0)
		case 0x200: // CTX_CREATE
			s.mu.Lock()
			id := s.nextID
			s.nextID++
			s.mu.Unlock()
			var resp [8]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3005)
			binary.LittleEndian.PutUint32(resp[4:8], id)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		case 0x201: // CTX_DESTROY
		case 0x202: // CTX_ATTACH
			s.attachDone <- binary.LittleEndian.Uint32(buf[8:12])
		case 0x203: // CTX_DETACH
			s.mu.Lock()
			s.detachedResIDs = append(s.detachedResIDs, binary.LittleEndian.Uint32(buf[12:16]))
			s.mu.Unlock()
		case 0x204: // RESOURCE_CREATE_3D
			size := binary.LittleEndian.Uint32(buf[48:52])
			mfd, err := unix.MemfdCreate("mock-kumquat", unix.MFD_CLOEXEC)
			if err != nil {
				return
			}
			_ = unix.Ftruncate(mfd, int64(size))
			s.mu.Lock()
			resID := s.nextID
			s.nextID++
			s.memfds[resID] = mfd
			s.mu.Unlock()
			var resp [52]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3006)
			binary.LittleEndian.PutUint32(resp[8:12], resID)
			_ = unix.Sendmsg(fd, resp[:], unix.UnixRights(mfd), nil, 0)
		case 0x205, 0x206: // TRANSFER_TO_HOST / TRANSFER_FROM_HOST
			var one [8]byte
			binary.LittleEndian.PutUint64(one[:], 1)
			for _, efd := range rfds {
				_, _ = unix.Write(efd, one[:])
				_ = unix.Close(efd)
			}
			s.xferDone <- struct{}{}
		case 0x207: // SUBMIT_3D
			cmdSize := binary.LittleEndian.Uint32(buf[16:20])
			flags := binary.LittleEndian.Uint32(buf[24:28])
			s.mu.Lock()
			s.lastSubmitCmd = append([]byte(nil), buf[32:32+cmdSize]...)
			s.mu.Unlock()
			if flags&1 != 0 {
				efd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
				if err != nil {
					return
				}
				s.mu.Lock()
				s.pendingFences = append(s.pendingFences, efd)
				fenceID := uint64(s.nextID)
				s.nextID++
				s.mu.Unlock()
				var resp [24]byte
				binary.LittleEndian.PutUint32(resp[0:4], 0x3007)
				binary.LittleEndian.PutUint64(resp[8:16], fenceID)
				_ = unix.Sendmsg(fd, resp[:], unix.UnixRights(efd), nil, 0)
			}
		case 0x400, 0x401, 0x402, 0x403:
			s.serveSyncobjCmd(fd, cmdType, buf[:n], rfds)
		case 0x404: // QUERY_HOST_CAPS
			var flags uint32 = 1 << 0 // GLES
			if s.enableVulkan {
				flags |= 1 << 1
			}
			if s.enableZink {
				flags |= 1 << 2
			}
			if s.enableVideo {
				flags |= 1 << 3
			}
			var resp [8]byte
			binary.LittleEndian.PutUint32(resp[0:4], 0x3404)
			binary.LittleEndian.PutUint32(resp[4:8], flags)
			_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
		}
	}
}

func (s *mockKumquatServer) signalLatestFence(t *testing.T) {
	t.Helper()
	s.mu.Lock()
	if len(s.pendingFences) == 0 {
		s.mu.Unlock()
		t.Fatal("no pending fence to signal")
	}
	efd := s.pendingFences[len(s.pendingFences)-1]
	s.mu.Unlock()
	var one [8]byte
	binary.LittleEndian.PutUint64(one[:], 1)
	if _, err := unix.Write(efd, one[:]); err != nil {
		t.Fatalf("signal eventfd: %v", err)
	}
}

func invokeIoctl(t *testing.T, ctx context.Context, fd *vfs.FileDescription, io usermem.IO, cmd uint32, addr hostarch.Addr) {
	t.Helper()
	var args arch.SyscallArguments
	args[1].Value = uintptr(cmd)
	args[2].Value = uintptr(addr)
	if _, err := fd.Ioctl(ctx, io, 0, args); err != nil {
		t.Fatalf("ioctl(%#x): %v", cmd, err)
	}
}

func TestVirtGPURenderNodeAndSyncLifecycle(t *testing.T) {
	srv := startMockKumquatServer(t)
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version: "1.0.2",
		Root:    &specs.Root{Path: rootfs},
		Process: &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{
			"dev.rosetta.virtgpu.socket": srv.sockPath,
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
	if err := r.Stage("virtgpu-probe", bootProbeStdio(t)); err != nil {
		t.Fatalf("Stage: %v", err)
	}

	ctx := r.Kernel.SupervisorContext()
	vfsObj := r.Kernel.VFS()
	root := r.rootMount.Root(ctx)
	defer root.DecRef(ctx)
	task := newVirtgpuTestTask(t, r, ctx, root)

	// 1. Verify /dev/dri/card0, /dev/dri/renderD128, and real SYSFS_MAGIC hierarchy.
	cardPop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/dri/card0")}
	cardSt, err := vfsObj.StatAt(ctx, r.RootCreds, cardPop, &vfs.StatOptions{})
	if err != nil || cardSt.Mode&linux.S_IFMT != linux.S_IFCHR || cardSt.RdevMajor != 226 || cardSt.RdevMinor != 0 {
		t.Fatalf("stat /dev/dri/card0: st=%+v err=%v", cardSt, err)
	}
	renderPop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/dri/renderD128")}
	st, err := vfsObj.StatAt(ctx, r.RootCreds, renderPop, &vfs.StatOptions{})
	if err != nil || st.Mode&linux.S_IFMT != linux.S_IFCHR || st.RdevMajor != 226 || st.RdevMinor != 128 {
		t.Fatalf("stat /dev/dri/renderD128: st=%+v err=%v", st, err)
	}
	for _, sysPath := range []string{
		"/sys/dev/char/226:0",
		"/sys/dev/char/226:128",
		"/sys/devices/platform/virtio_gpu/drm/card0/card0-DSI-1/modes",
	} {
		sfs, err := vfsObj.StatFSAt(ctx, r.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(sysPath)})
		if err != nil || sfs.Type != linux.SYSFS_MAGIC {
			t.Fatalf("StatFSAt(%s) = %#x, %v; want SYSFS_MAGIC (%#x)", sysPath, sfs.Type, err, uint64(linux.SYSFS_MAGIC))
		}
	}
	subsysTarget, err := vfsObj.ReadlinkAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/sys/dev/char/226:128/device/subsystem"),
	})
	if err != nil || subsysTarget != "../../../bus/platform" {
		t.Fatalf("readlink subsystem = %q, err=%v", subsysTarget, err)
	}
	modalias, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/dev/char/226:128/device/uevent")
	if err != nil || modalias != "DRIVER=virtio_gpu\nMODALIAS=platform:virtio_gpu\n" {
		t.Fatalf("device/uevent = %q, err=%v", modalias, err)
	}
	udevCard, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/run/udev/data/c226:0")
	if err != nil || !strings.Contains(udevCard, "I:1000000\n") || !strings.Contains(udevCard, "G:master-of-seat\n") {
		t.Fatalf("/run/udev/data/c226:0 = %q, err=%v", udevCard, err)
	}

	// 2. Open /dev/dri/renderD128 and exercise DRM + virtio-gpu ioctls.
	drm1, err := vfsObj.OpenAt(ctx, r.RootCreds, renderPop, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open renderD128: %v", err)
	}
	defer drm1.DecRef(ctx)

	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	const argOff = 64

	// DRM_IOCTL_VERSION -> name == "virtio_gpu", major == 0.
	binary.LittleEndian.PutUint64(buf[argOff+16:argOff+24], 32)
	binary.LittleEndian.PutUint64(buf[argOff+24:argOff+32], uint64(testAddr(256)))
	invokeIoctl(t, task, drm1, mem, testIocVersion, testAddr(argOff))
	if got := string(buf[256 : 256+10]); got != "virtio_gpu" || binary.LittleEndian.Uint32(buf[argOff:argOff+4]) != 0 {
		t.Fatalf("DRM_IOCTL_VERSION name=%q major=%d", got, binary.LittleEndian.Uint32(buf[argOff:argOff+4]))
	}

	// DRM_IOCTL_GET_CAP(PRIME) -> IMPORT | EXPORT.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], 0x5)
	invokeIoctl(t, task, drm1, mem, testIocGetCap, testAddr(argOff))
	if val := binary.LittleEndian.Uint64(buf[argOff+8 : argOff+16]); val != 3 {
		t.Fatalf("DRM_CAP_PRIME = %d, want 3", val)
	}

	// VIRTGPU_GETPARAM(SUPPORTED_CAPSET_IDs) -> faithful to host (only bit 8 when GLES-only).
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], 7)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(512)))
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuGetParam, testAddr(argOff))
	capMask := binary.LittleEndian.Uint64(buf[512:520])
	if capMask != (1 << 8) {
		t.Fatalf("SUPPORTED_CAPSET_IDs = %#x, want %#x (no Vulkan capset on GLES-only host)", capMask, uint64(1<<8))
	}
	env, err := r.applyGraphicsEnv([]string{"FOO=1"})
	if err != nil {
		t.Fatalf("applyGraphicsEnv: %v", err)
	}
	if envValue(env, "VK_DRIVER_FILES") != "" || envValue(env, "LIBVA_DRIVER_NAME") != "" ||
		envValue(env, "GFXSTREAM_TRANSPORT") != "virtio-gpu-pipe" ||
		envValue(env, "GFXSTREAM_TESTDATA_PATH") != guestGraphicsLibDir+"/private" {
		t.Fatalf("GLES-only host unexpected env: %v", env)
	}

	// VIRTGPU_GET_CAPS(capset=8).
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 8)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(600)))
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 16)
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuGetCaps, testAddr(argOff))
	if got := binary.LittleEndian.Uint32(buf[600:604]); got != 0x12345678 {
		t.Fatalf("GET_CAPS(8) = %#x, want 0x12345678", got)
	}

	// VIRTGPU_CONTEXT_INIT(capset=8) succeeds once, returns EEXIST on second call.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[700:708], 1) // CAPSET_ID
	binary.LittleEndian.PutUint64(buf[708:716], 8)
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(700)))
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuCtxInit, testAddr(argOff))
	var dupArgs arch.SyscallArguments
	dupArgs[1].Value = testIocVirtgpuCtxInit
	dupArgs[2].Value = uintptr(testAddr(argOff))
	if _, err := drm1.Ioctl(task, mem, 0, dupArgs); !linuxerr.Equals(linuxerr.EEXIST, err) {
		t.Fatalf("second CONTEXT_INIT err = %v, want EEXIST", err)
	}

	// 3. VIRTGPU_RESOURCE_CREATE + VIRTGPU_MAP + ConfigureMMap shared memory visibility.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+12:argOff+16], 64)   // width
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 1)    // height
	binary.LittleEndian.PutUint32(buf[argOff+48:argOff+52], 4096) // size
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuResCreate, testAddr(argOff))
	boHandle := binary.LittleEndian.Uint32(buf[argOff+40 : argOff+44])
	resHandle := binary.LittleEndian.Uint32(buf[argOff+44 : argOff+48])
	if boHandle == 0 || resHandle < 0x4000_0000 {
		t.Fatalf("RESOURCE_CREATE bo=%d res=%#x", boHandle, resHandle)
	}

	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], boHandle)
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuMap, testAddr(argOff))
	mmapOff := binary.LittleEndian.Uint64(buf[argOff : argOff+8])

	mmapOpts := memmap.MMapOpts{Length: 4096, Offset: mmapOff, Perms: hostarch.ReadWrite, MaxPerms: hostarch.ReadWrite}
	if err := drm1.ConfigureMMap(task, &mmapOpts); err != nil {
		t.Fatalf("ConfigureMMap: %v", err)
	}
	defer mmapOpts.MappingIdentity.DecRef(task)
	trs, err := mmapOpts.Mappable.Translate(task, memmap.MappableRange{Start: 0, End: 4096}, memmap.MappableRange{Start: 0, End: 4096}, hostarch.ReadWrite)
	if err != nil || len(trs) != 1 {
		t.Fatalf("Translate: trs=%+v err=%v", trs, err)
	}
	srv.mu.Lock()
	hostMemFD := srv.memfds[resHandle]
	srv.mu.Unlock()
	if _, err := unix.Pwrite(hostMemFD, []byte("ROSETTA-GPU"), 0); err != nil {
		t.Fatalf("host pwrite: %v", err)
	}
	blocks, err := trs[0].File.MapInternal(memmap.FileRange{Start: 0, End: 11}, hostarch.Read)
	if err != nil {
		t.Fatalf("MapInternal: %v", err)
	}
	if gotBytes := blocks.Head().ToSlice(); !bytes.Equal(gotBytes, []byte("ROSETTA-GPU")) {
		t.Fatalf("shared memfd read = %q", gotBytes)
	}

	// 4. TRANSFER_TO_HOST + TRANSFER_FROM_HOST + VIRTGPU_WAIT.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], boHandle)
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 64)
	binary.LittleEndian.PutUint32(buf[argOff+20:argOff+24], 1)
	binary.LittleEndian.PutUint32(buf[argOff+24:argOff+28], 1)
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuXferTo, testAddr(argOff))
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuXferFrom, testAddr(argOff))
	for range 2 {
		select {
		case <-srv.xferDone:
		case <-time.After(3 * time.Second):
			t.Fatal("timed out waiting for mock Kumquat transfer signals")
		}
	}
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], boHandle)
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuWait, testAddr(argOff))

	// 5. EXECBUFFER with FENCE_FD_OUT + BO handle -> NOWAIT returns EBUSY, sync_file & dma-buf wake on signal.
	copy(buf[800:], []byte{0xde, 0xad, 0xbe, 0xef})
	binary.LittleEndian.PutUint32(buf[832:836], boHandle)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 0x2) // FENCE_FD_OUT
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 4)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(800)))
	binary.LittleEndian.PutUint64(buf[argOff+16:argOff+24], uint64(testAddr(832)))
	binary.LittleEndian.PutUint32(buf[argOff+24:argOff+28], 1)
	invokeIoctl(t, task, drm1, mem, testIocVirtgpuExecbuf, testAddr(argOff))
	syncFDNum := int32(binary.LittleEndian.Uint32(buf[argOff+28 : argOff+32]))
	syncFile := task.GetFile(syncFDNum)
	if syncFile == nil {
		t.Fatalf("missing exported sync_file fd %d", syncFDNum)
	}
	defer syncFile.DecRef(task)
	if syncFile.Readiness(waiter.ReadableEvents) != 0 {
		t.Fatal("unsignaled sync_file reported readable")
	}
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], boHandle)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 1) // VIRTGPU_WAIT_NOWAIT
	var nowaitArgs arch.SyscallArguments
	nowaitArgs[1].Value = testIocVirtgpuWait
	nowaitArgs[2].Value = uintptr(testAddr(argOff))
	if _, err := drm1.Ioctl(task, mem, 0, nowaitArgs); !linuxerr.Equals(linuxerr.EBUSY, err) {
		t.Fatalf("VIRTGPU_WAIT(NOWAIT) err = %v, want EBUSY", err)
	}

	// Export PRIME dma-buf FD and import the unsignaled sync_file as a write fence.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], boHandle)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 0o2000000) // DRM_CLOEXEC
	invokeIoctl(t, task, drm1, mem, testIocPrimeHandleToFD, testAddr(argOff))
	dmabufFDNum := int32(binary.LittleEndian.Uint32(buf[argOff+8 : argOff+12]))
	dmabufFile := task.GetFile(dmabufFDNum)
	if dmabufFile == nil {
		t.Fatalf("missing exported dmabuf fd %d", dmabufFDNum)
	}
	defer dmabufFile.DecRef(task)

	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 2) // DMA_BUF_SYNC_WRITE
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], uint32(syncFDNum))
	invokeIoctl(t, task, dmabufFile, mem, testIocDmabufImportSync, testAddr(argOff))
	if dmabufFile.Readiness(waiter.ReadableEvents) != 0 {
		t.Fatal("dmabuf with unsignaled write fence reported readable")
	}

	// Waiter wakes asynchronously when host signals the Kumquat eventfd.
	waitEntry, wakeCh := waiter.NewChannelEntry(waiter.ReadableEvents)
	if err := dmabufFile.EventRegister(&waitEntry); err != nil {
		t.Fatalf("dmabuf EventRegister: %v", err)
	}
	defer dmabufFile.EventUnregister(&waitEntry)
	srv.signalLatestFence(t)
	select {
	case <-wakeCh:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for dmabuf fence readiness")
	}
	if dmabufFile.Readiness(waiter.ReadableEvents) != waiter.ReadableEvents {
		t.Fatal("dmabuf did not become readable after fence signal")
	}

	// SYNC_IOC_FILE_INFO reports status == 1 after signal, plus EXPORT_SYNC_FILE & SYNC_IOC_MERGE.
	clear(buf[argOff : argOff+64])
	invokeIoctl(t, task, syncFile, mem, testIocSyncFileInfo, testAddr(argOff))
	if status := binary.LittleEndian.Uint32(buf[argOff+32 : argOff+36]); status != 1 {
		t.Fatalf("SYNC_IOC_FILE_INFO status = %d, want 1", status)
	}
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], 1) // DMA_BUF_SYNC_READ | START
	invokeIoctl(t, task, dmabufFile, mem, testIocDmabufSync, testAddr(argOff))
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1) // DMA_BUF_SYNC_READ
	invokeIoctl(t, task, dmabufFile, mem, testIocDmabufExportSync, testAddr(argOff))
	exportedSyncFD := int32(binary.LittleEndian.Uint32(buf[argOff+4 : argOff+8]))
	clear(buf[argOff : argOff+64])
	copy(buf[argOff:argOff+6], "merged")
	binary.LittleEndian.PutUint32(buf[argOff+32:argOff+36], uint32(exportedSyncFD))
	invokeIoctl(t, task, syncFile, mem, testIocSyncMerge, testAddr(argOff))

	// 6. Second /dev/dri/renderD128 client (no CONTEXT_INIT) imports dma-buf twice (refcounted) & queries RESOURCE_INFO.
	drm2, err := vfsObj.OpenAt(ctx, r.RootCreds, renderPop, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open second renderD128: %v", err)
	}
	defer drm2.DecRef(ctx)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], uint32(dmabufFDNum))
	invokeIoctl(t, task, drm2, mem, testIocPrimeFDToHandle, testAddr(argOff))
	importedHandle := binary.LittleEndian.Uint32(buf[argOff : argOff+4])
	// Duplicate import on the same drmFD must share handle and increment refcount.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], uint32(dmabufFDNum))
	invokeIoctl(t, task, drm2, mem, testIocPrimeFDToHandle, testAddr(argOff))
	if dupHandle := binary.LittleEndian.Uint32(buf[argOff : argOff+4]); dupHandle != importedHandle {
		t.Fatalf("duplicate PRIME_FD_TO_HANDLE = %d, want %d", dupHandle, importedHandle)
	}
	select {
	case attachCtx := <-srv.attachDone:
		if attachCtx == 0 {
			t.Fatalf("expected non-zero implicit ctx attach on drm2, got 0")
		}
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for CTX_ATTACH on drm2")
	}
	select {
	case extra := <-srv.attachDone:
		t.Fatalf("unexpected duplicate CTX_ATTACH ctx=%#x on drm2", extra)
	default:
	}
	// First GEM_CLOSE drops refcount 2 -> 1 without detaching.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], importedHandle)
	invokeIoctl(t, task, drm2, mem, testIocGemClose, testAddr(argOff))
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], importedHandle)
	invokeIoctl(t, task, drm2, mem, testIocVirtgpuResInfo, testAddr(argOff))
	if gotRes := binary.LittleEndian.Uint32(buf[argOff+4 : argOff+8]); gotRes != resHandle {
		t.Fatalf("RESOURCE_INFO res_handle = %#x, want %#x", gotRes, resHandle)
	}
	if gotSize := binary.LittleEndian.Uint32(buf[argOff+8 : argOff+12]); gotSize != 4096 {
		t.Fatalf("RESOURCE_INFO size = %d, want 4096", gotSize)
	}
	// Second GEM_CLOSE drops refcount 1 -> 0 and detaches from drm2's implicit context.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], importedHandle)
	invokeIoctl(t, task, drm2, mem, testIocGemClose, testAddr(argOff))
}

func newVirtgpuTestTask(t *testing.T, r *Runtime, ctx context.Context, root vfs.VirtualDentry) *kernel.Task {
	t.Helper()
	tg := r.Kernel.NewThreadGroup(r.pidNS, kernel.NewSignalHandlers(), linux.SIGCHLD, r.limits)
	fsCtx := kernel.NewFSContext(root, root, 0)
	r.fdTable.IncRef()
	r.TaskCreds.UserNamespace.IncRef()
	r.utsNS.IncRef()
	r.ipcNS.IncRef()
	cgroupNS := r.Kernel.NewCgroupNamespace(ctx, r.Kernel.Cgroup2FS().RootCgroup(), r.UserNS)
	r.rootMount.IncRef()
	netNS := r.Kernel.RootNetworkNamespace()
	netNS.IncRef()
	task, err := r.Kernel.TaskSet().NewTask(ctx, &kernel.TaskConfig{
		Kernel:           r.Kernel,
		ThreadGroup:      tg,
		TaskImage:        &kernel.TaskImage{Name: "virtgpu-test"},
		FSContext:        fsCtx,
		FDTable:          r.fdTable,
		Credentials:      r.TaskCreds,
		AllowedCPUMask:   sched.NewFullCPUSet(1),
		NetworkNamespace: netNS,
		UTSNamespace:     r.utsNS,
		IPCNamespace:     r.ipcNS,
		CgroupNamespace:  cgroupNS,
		MountNamespace:   r.rootMount,
		UserCounters:     r.Kernel.GetUserCounters(r.TaskCreds.RealKUID),
		ContainerID:      r.ID,
		Origin:           kernel.OriginExec,
		Personality:      linux.PER_LINUX,
	})
	if err != nil {
		tg.Release(ctx)
		t.Fatalf("NewTask: %v", err)
	}
	return task
}

func readGuestTextFile(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, root vfs.VirtualDentry, p string) (string, error) {
	fd, err := vfsObj.OpenAt(ctx, creds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse(p),
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		return "", err
	}
	defer fd.DecRef(ctx)
	var out [256]byte
	n, err := fd.Read(ctx, usermem.BytesIOSequence(out[:]), vfs.ReadOptions{})
	if err != nil {
		return "", err
	}
	return string(out[:n]), nil
}

func TestVirtGPUResourceCreateBlobAndVulkanEnv(t *testing.T) {
	srv := startMockKumquatServerWithVulkan(t, true)
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version: "1.0.2",
		Root:    &specs.Root{Path: rootfs},
		Process: &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{
			"dev.rosetta.virtgpu.socket": srv.sockPath,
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
	if err := r.Stage("virtgpu-vk-probe", bootProbeStdio(t)); err != nil {
		t.Fatalf("Stage: %v", err)
	}

	env, err := r.applyGraphicsEnv([]string{"A=1", "LD_LIBRARY_PATH=" + guestGraphicsLibDir})
	if err != nil {
		t.Fatalf("applyGraphicsEnv: %v", err)
	}
	if got := envValue(env, "VK_DRIVER_FILES"); got != assets.OptMountPath+"/graphics/share/vulkan/icd.d/asl_icd.aarch64.json" {
		t.Fatalf("applyGraphicsEnv VK_DRIVER_FILES = %q", got)
	}
	if got := envValue(env, "LD_LIBRARY_PATH"); got != guestGraphicsLibDir {
		t.Fatalf("default LD_LIBRARY_PATH = %q, want %q", got, guestGraphicsLibDir)
	}
	if _, err := r.applyGraphicsEnv([]string{"ASL_GL_BACKEND=zink"}); err == nil {
		t.Fatal("expected error for ASL_GL_BACKEND=zink without HOST_CAP_ZINK")
	}
	r.graphicsCaps.HasZink = true
	zinkDefault, err := r.applyGraphicsEnv([]string{"LD_LIBRARY_PATH=" + guestGraphicsLibDir})
	if err != nil {
		t.Fatalf("applyGraphicsEnv zink-capable default: %v", err)
	}
	if got := envValue(zinkDefault, "LD_LIBRARY_PATH"); got != guestGraphicsLibDir {
		t.Fatalf("zink-capable host without opt-in LD_LIBRARY_PATH = %q, want %q", got, guestGraphicsLibDir)
	}
	override, err := r.applyGraphicsEnv([]string{"VK_DRIVER_FILES=/custom.json", "ASL_GL_BACKEND=zink", "LD_LIBRARY_PATH=" + guestGraphicsLibDir})
	if err != nil {
		t.Fatalf("applyGraphicsEnv zink override: %v", err)
	}
	if got := envValue(override, "VK_DRIVER_FILES"); got != "/custom.json" {
		t.Fatalf("applyGraphicsEnv clobbered explicit VK_DRIVER_FILES: %v", override)
	}
	if got := envValue(override, "LD_LIBRARY_PATH"); got != guestGraphicsZinkLibDir+":"+guestGraphicsLibDir {
		t.Fatalf("ASL_GL_BACKEND=zink LD_LIBRARY_PATH = %q", got)
	}
	if got := envValue(override, "MESA_LOADER_DRIVER_OVERRIDE"); got != "zink" {
		t.Fatalf("ASL_GL_BACKEND=zink MESA_LOADER_DRIVER_OVERRIDE = %q, want zink", got)
	}
	for _, bad := range []string{"ASL_GL_BACKEND=mobileglues", "ASL_GL_BACKEND=bogus"} {
		if _, err := r.applyGraphicsEnv([]string{bad}); err == nil {
			t.Fatalf("expected error for %s", bad)
		}
	}

	ctx := r.Kernel.SupervisorContext()
	vfsObj := r.Kernel.VFS()
	root := r.rootMount.Root(ctx)
	defer root.DecRef(ctx)
	task := newVirtgpuTestTask(t, r, ctx, root)

	drm, err := vfsObj.OpenAt(task, r.TaskCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse("/dev/dri/renderD128"),
	}, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open renderD128: %v", err)
	}
	defer drm.DecRef(task)

	buf := make([]byte, 4096)
	mem := &usermem.BytesIO{Bytes: buf}
	const argOff = 64

	// SUPPORTED_CAPSET_IDs includes both bit 3 (Vulkan) and bit 8 (GLES).
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], 7)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(512)))
	invokeIoctl(t, task, drm, mem, testIocVirtgpuGetParam, testAddr(argOff))
	if got := binary.LittleEndian.Uint64(buf[512:520]); got != ((1 << 3) | (1 << 8)) {
		t.Fatalf("SUPPORTED_CAPSET_IDs = %#x, want %#x", got, uint64((1<<3)|(1<<8)))
	}

	// CONTEXT_INIT(capset=3).
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[700:708], 1)
	binary.LittleEndian.PutUint64(buf[708:716], 3)
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(700)))
	invokeIoctl(t, task, drm, mem, testIocVirtgpuCtxInit, testAddr(argOff))

	// RESOURCE_CREATE_BLOB (blob_id=42 -> MEM_DMABUF) with embedded command.
	clear(buf[argOff : argOff+64])
	copy(buf[800:804], []byte{0xde, 0xad, 0xbe, 0xef})
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 2)   // VIRTGPU_BLOB_MEM_HOST3D
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 3) // MAPPABLE | SHAREABLE
	binary.LittleEndian.PutUint64(buf[argOff+16:argOff+24], 8192)
	binary.LittleEndian.PutUint32(buf[argOff+28:argOff+32], 4) // cmd_size
	binary.LittleEndian.PutUint64(buf[argOff+32:argOff+40], uint64(testAddr(800)))
	binary.LittleEndian.PutUint64(buf[argOff+40:argOff+48], 42) // blob_id
	invokeIoctl(t, task, drm, mem, testIocVirtgpuResCreateBlob, testAddr(argOff))
	boHandle := binary.LittleEndian.Uint32(buf[argOff+8 : argOff+12])
	resHandle := binary.LittleEndian.Uint32(buf[argOff+12 : argOff+16])
	if boHandle == 0 || resHandle < 0x4000_0000 {
		t.Fatalf("RESOURCE_CREATE_BLOB bo=%d res=%#x", boHandle, resHandle)
	}
	srv.mu.Lock()
	gotCmd := append([]byte(nil), srv.lastSubmitCmd...)
	srv.mu.Unlock()
	if !bytes.Equal(gotCmd, []byte{0xde, 0xad, 0xbe, 0xef}) {
		t.Fatalf("embedded blob cmd = %x, want deadbeef", gotCmd)
	}

	// Verify exported dmabufFD supports lseek(SEEK_END) and its memmap.File marks
	// RequiresSharedMapping() and NoIdleCache().
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], boHandle)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 0o2000000|0x2)
	invokeIoctl(t, task, drm, mem, testIocPrimeHandleToFD, testAddr(argOff))
	dmabufFDNum := int32(binary.LittleEndian.Uint32(buf[argOff+8 : argOff+12]))
	dmabufFile := task.GetFile(dmabufFDNum)
	if dmabufFile == nil {
		t.Fatalf("exported dmabuf fd %d missing", dmabufFDNum)
	}
	defer dmabufFile.DecRef(task)

	if sz, err := dmabufFile.Seek(task, 0, linux.SEEK_END); err != nil || sz != 8192 {
		t.Fatalf("dmabuf Seek(SEEK_END) = %d, %v; want 8192, nil", sz, err)
	}
	if pos, err := dmabufFile.Seek(task, 0, linux.SEEK_SET); err != nil || pos != 0 {
		t.Fatalf("dmabuf Seek(SEEK_SET) = %d, %v; want 0, nil", pos, err)
	}

	opts := memmap.MMapOpts{Length: 8192, MaxPerms: hostarch.ReadWrite}
	if err := dmabufFile.ConfigureMMap(task, &opts); err != nil {
		t.Fatalf("ConfigureMMap: %v", err)
	}
	defer opts.MappingIdentity.DecRef(task)
	trans, err := opts.Mappable.Translate(task, memmap.MappableRange{Start: 0, End: 4096}, memmap.MappableRange{Start: 0, End: 8192}, hostarch.Read)
	if err != nil || len(trans) != 1 {
		t.Fatalf("Translate = %v, %v", trans, err)
	}
	reqShared, ok := trans[0].File.(interface{ RequiresSharedMapping() bool })
	if !ok || !reqShared.RequiresSharedMapping() {
		t.Fatal("dmabuf blob backing must report RequiresSharedMapping() == true")
	}
	noIdle, ok := trans[0].File.(interface{ NoIdleCache() bool })
	if !ok || !noIdle.NoIdleCache() {
		t.Fatal("dmabuf blob backing must report NoIdleCache() == true")
	}
}
