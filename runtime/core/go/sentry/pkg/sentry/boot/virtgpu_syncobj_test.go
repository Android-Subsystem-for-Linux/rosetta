//go:build linux || android

package boot

import (
	"encoding/binary"
	"math"
	"sync/atomic"
	"testing"
	"unsafe"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	testIocSyncobjCreate         = 0xc00864bf
	testIocSyncobjDestroy        = 0xc00864c0
	testIocSyncobjHandleToFD     = 0xc01064c1
	testIocSyncobjFDToHandle     = 0xc01064c2
	testIocSyncobjWait           = 0xc02864c3
	testIocSyncobjReset          = 0xc01064c4
	testIocSyncobjSignal         = 0xc01064c5
	testIocSyncobjTimelineWait   = 0xc03064ca
	testIocSyncobjQuery          = 0xc01864cb
	testIocSyncobjTransfer       = 0xc02064cc
	testIocSyncobjTimelineSignal = 0xc01864cd
)

func (s *mockKumquatServer) serveSyncobjCmd(fd int, cmdType uint32, buf []byte, rfds []int) {
	switch cmdType {
	case 0x400: // SYNC_CREATE
		flags := binary.LittleEndian.Uint32(buf[4:8])
		mfd, err := unix.MemfdCreate("mock-syncobj", unix.MFD_CLOEXEC)
		if err != nil {
			return
		}
		_ = unix.Ftruncate(mfd, 4096)
		page, err := unix.Mmap(mfd, 0, 4096, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
		if err != nil {
			_ = unix.Close(mfd)
			return
		}
		if flags&1 != 0 {
			atomic.StoreUint64((*uint64)(unsafe.Pointer(&page[0])), 1)
			atomic.StoreUint64((*uint64)(unsafe.Pointer(&page[8])), 1)
		}
		nfd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
		if err != nil {
			_ = unix.Munmap(page)
			_ = unix.Close(mfd)
			return
		}
		s.mu.Lock()
		id := s.nextID
		s.nextID++
		s.syncobjs[id] = &mockSyncobj{
			carrierFD:  mfd,
			notifyFD:   nfd,
			page:       page,
			lastFence:  -1,
			signalChan: make(chan uint64, 16),
		}
		s.mu.Unlock()
		var resp [8]byte
		binary.LittleEndian.PutUint32(resp[0:4], 0x3400)
		binary.LittleEndian.PutUint32(resp[4:8], id)
		_ = unix.Sendmsg(fd, resp[:], unix.UnixRights(mfd, nfd), nil, 0)
	case 0x401: // SYNC_DESTROY
		id := binary.LittleEndian.Uint32(buf[4:8])
		s.mu.Lock()
		so := s.syncobjs[id]
		delete(s.syncobjs, id)
		s.mu.Unlock()
		if so != nil {
			_ = unix.Munmap(so.page)
			_ = unix.Close(so.carrierFD)
			_ = unix.Close(so.notifyFD)
			if so.lastFence >= 0 {
				_ = unix.Close(so.lastFence)
			}
		}
	case 0x402: // SYNC_SIGNAL_POINT
		flags := binary.LittleEndian.Uint32(buf[4:8])
		id := binary.LittleEndian.Uint32(buf[8:12])
		point := binary.LittleEndian.Uint64(buf[16:24])
		s.mu.Lock()
		so := s.syncobjs[id]
		if so != nil {
			if flags&1 != 0 {
				atomic.StoreUint64((*uint64)(unsafe.Pointer(&so.page[0])), 0)
				atomic.StoreUint64((*uint64)(unsafe.Pointer(&so.page[8])), 0)
				if so.lastFence >= 0 {
					_ = unix.Close(so.lastFence)
					so.lastFence = -1
				}
			} else {
				so.lastPoint = point
				if so.lastFence >= 0 {
					_ = unix.Close(so.lastFence)
					so.lastFence = -1
				}
				if len(rfds) > 0 {
					so.lastFence = rfds[0]
					rfds = rfds[1:]
				}
				select {
				case so.signalChan <- point:
				default:
				}
			}
		}
		s.mu.Unlock()
		for _, extra := range rfds {
			_ = unix.Close(extra)
		}
	case 0x403: // SYNC_EXPORT_POINT
		id := binary.LittleEndian.Uint32(buf[8:12])
		point := binary.LittleEndian.Uint64(buf[16:24])
		s.mu.Lock()
		so := s.syncobjs[id]
		status := uint32(2) // unavailable
		if so != nil {
			sig := atomic.LoadUint64((*uint64)(unsafe.Pointer(&so.page[8])))
			if (point == 0 && sig >= 1) || (point > 0 && sig >= point) {
				status = 0 // already signaled
			}
		}
		s.mu.Unlock()
		var resp [8]byte
		binary.LittleEndian.PutUint32(resp[0:4], 0x3403)
		binary.LittleEndian.PutUint32(resp[4:8], status)
		_ = unix.Sendmsg(fd, resp[:], nil, nil, 0)
	}
}

func (s *mockKumquatServer) hostSignalSyncobj(t *testing.T, id uint32, point uint64) {
	t.Helper()
	s.mu.Lock()
	defer s.mu.Unlock()
	so := s.syncobjs[id]
	if so == nil {
		t.Fatalf("missing mock syncobj %d", id)
	}
	atomic.StoreUint64((*uint64)(unsafe.Pointer(&so.page[0])), point)
	atomic.StoreUint64((*uint64)(unsafe.Pointer(&so.page[8])), point)
	var one [8]byte
	binary.LittleEndian.PutUint64(one[:], 1)
	if _, err := unix.Write(so.notifyFD, one[:]); err != nil {
		t.Fatalf("write notifyFD: %v", err)
	}
}

func TestVirtGPUSyncobjTimelineAndExecbuf(t *testing.T) {
	srv := startMockKumquatServerWithVulkan(t, true)
	r, _, root, task := stageTestRuntime(
		t,
		"virtgpu-syncobj",
		map[string]string{"dev.asl.virtgpu.socket": srv.sockPath},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)
	vfsObj := r.Kernel.VFS()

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

	// 1. DRM_CAP_SYNCOBJ and DRM_CAP_SYNCOBJ_TIMELINE both report 1.
	for _, capID := range []uint64{0x13, 0x14} {
		clear(buf[argOff : argOff+64])
		binary.LittleEndian.PutUint64(buf[argOff:argOff+8], capID)
		invokeIoctl(t, task, drm, mem, testIocGetCap, testAddr(argOff))
		if val := binary.LittleEndian.Uint64(buf[argOff+8 : argOff+16]); val != 1 {
			t.Fatalf("DRM_CAP(%#x) = %d, want 1", capID, val)
		}
	}

	// 2. Create timeline syncobj, export as syncobj FD, and verify cross-handle import.
	clear(buf[argOff : argOff+64])
	invokeIoctl(t, task, drm, mem, testIocSyncobjCreate, testAddr(argOff))
	timelineH := binary.LittleEndian.Uint32(buf[argOff : argOff+4])
	if timelineH == 0 {
		t.Fatal("SYNCOBJ_CREATE returned handle 0")
	}

	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], timelineH)
	invokeIoctl(t, task, drm, mem, testIocSyncobjHandleToFD, testAddr(argOff))
	syncobjFDNum := int32(binary.LittleEndian.Uint32(buf[argOff+8 : argOff+12]))
	syncobjFile := task.GetFile(syncobjFDNum)
	if syncobjFile == nil {
		t.Fatalf("missing exported syncobj fd %d", syncobjFDNum)
	}
	defer syncobjFile.DecRef(task)

	// Import into a second handle on the same DRM FD (must share the same timeline).
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+8:argOff+12], uint32(syncobjFDNum))
	invokeIoctl(t, task, drm, mem, testIocSyncobjFDToHandle, testAddr(argOff))
	aliasH := binary.LittleEndian.Uint32(buf[argOff : argOff+4])
	if aliasH == 0 || aliasH == timelineH {
		t.Fatalf("FD_TO_HANDLE aliasH = %d (orig %d)", aliasH, timelineH)
	}

	// 3. Unmaterialized TIMELINE_WAIT without WAIT_FOR_SUBMIT returns EINVAL; with WAIT_AVAILABLE + 0 timeout returns ETIME.
	binary.LittleEndian.PutUint32(buf[512:516], timelineH)
	binary.LittleEndian.PutUint64(buf[520:528], 5)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(520)))
	binary.LittleEndian.PutUint32(buf[argOff+24:argOff+28], 1)
	var rawArgs arch.SyscallArguments
	rawArgs[1].Value = testIocSyncobjTimelineWait
	rawArgs[2].Value = uintptr(testAddr(argOff))
	if _, err := drm.Ioctl(task, mem, 0, rawArgs); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("unmaterialized TIMELINE_WAIT err = %v, want EINVAL", err)
	}
	binary.LittleEndian.PutUint32(buf[argOff+28:argOff+32], 4) // WAIT_AVAILABLE, timeout=0
	if _, err := drm.Ioctl(task, mem, 0, rawArgs); !linuxerr.Equals(linuxerr.ETIME, err) {
		t.Fatalf("TIMELINE_WAIT(WAIT_AVAILABLE, timeout=0) err = %v, want ETIME", err)
	}

	// 4. Initialize virtgpu context, then EXECBUFFER with out_syncobjs attaches async host fence to timeline point 5 without blocking.
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[700:708], 1) // CAPSET_ID
	binary.LittleEndian.PutUint64(buf[708:716], 8)
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(700)))
	invokeIoctl(t, task, drm, mem, testIocVirtgpuCtxInit, testAddr(argOff))

	copy(buf[800:804], []byte{1, 2, 3, 4})
	binary.LittleEndian.PutUint32(buf[832:836], timelineH)
	binary.LittleEndian.PutUint32(buf[836:840], 0)
	binary.LittleEndian.PutUint64(buf[840:848], 5)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 4)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(800)))
	binary.LittleEndian.PutUint32(buf[argOff+36:argOff+40], 16) // syncobj_stride
	binary.LittleEndian.PutUint32(buf[argOff+44:argOff+48], 1)  // num_out_syncobjs
	binary.LittleEndian.PutUint64(buf[argOff+56:argOff+64], uint64(testAddr(832)))
	invokeIoctl(t, task, drm, mem, testIocVirtgpuExecbuf, testAddr(argOff))

	// QUERY(LAST_SUBMITTED) == 5 immediately, QUERY(signaled) == 0 until host fence fires.
	binary.LittleEndian.PutUint32(buf[512:516], aliasH)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(520)))
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 1)
	binary.LittleEndian.PutUint32(buf[argOff+20:argOff+24], 1) // LAST_SUBMITTED
	invokeIoctl(t, task, drm, mem, testIocSyncobjQuery, testAddr(argOff))
	if got := binary.LittleEndian.Uint64(buf[520:528]); got != 5 {
		t.Fatalf("QUERY(LAST_SUBMITTED) = %d, want 5", got)
	}
	binary.LittleEndian.PutUint32(buf[argOff+20:argOff+24], 0)
	invokeIoctl(t, task, drm, mem, testIocSyncobjQuery, testAddr(argOff))
	if got := binary.LittleEndian.Uint64(buf[520:528]); got != 0 {
		t.Fatalf("QUERY(signaled before fence) = %d, want 0", got)
	}

	// TRANSFER point 5 -> binary temp syncobj, export sync_file, verify host fence signal wakes it.
	clear(buf[argOff : argOff+64])
	invokeIoctl(t, task, drm, mem, testIocSyncobjCreate, testAddr(argOff))
	tmpBin := binary.LittleEndian.Uint32(buf[argOff : argOff+4])
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], timelineH)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], tmpBin)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], 5)
	binary.LittleEndian.PutUint64(buf[argOff+16:argOff+24], 0)
	invokeIoctl(t, task, drm, mem, testIocSyncobjTransfer, testAddr(argOff))

	srv.signalLatestFence(t)

	// TIMELINE_WAIT on point 5 succeeds immediately once host fence signals, and QUERY == 5.
	binary.LittleEndian.PutUint32(buf[512:516], aliasH)
	binary.LittleEndian.PutUint64(buf[520:528], 5)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(520)))
	binary.LittleEndian.PutUint64(buf[argOff+16:argOff+24], uint64(math.MaxInt64))
	binary.LittleEndian.PutUint32(buf[argOff+24:argOff+28], 1)
	invokeIoctl(t, task, drm, mem, testIocSyncobjTimelineWait, testAddr(argOff))

	// 5. Host-side release point via shared page + notifyFD wakes guest waiters and TIMELINE_WAIT.
	srv.mu.Lock()
	var hostSyncID uint32
	for id := range srv.syncobjs {
		if hostSyncID == 0 || id < hostSyncID {
			hostSyncID = id
		}
	}
	srv.mu.Unlock()

	// Before host signals point 9, TIMELINE_WAIT(WAIT_FOR_SUBMIT, timeout=0) must return ETIME.
	binary.LittleEndian.PutUint32(buf[512:516], timelineH)
	binary.LittleEndian.PutUint64(buf[520:528], 9)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(520)))
	binary.LittleEndian.PutUint32(buf[argOff+24:argOff+28], 1)
	binary.LittleEndian.PutUint32(buf[argOff+28:argOff+32], 2) // WAIT_FOR_SUBMIT, timeout=0
	if _, err := drm.Ioctl(task, mem, 0, rawArgs); !linuxerr.Equals(linuxerr.ETIME, err) {
		t.Fatalf("TIMELINE_WAIT(WAIT_FOR_SUBMIT, timeout=0 before host signal) err = %v, want ETIME", err)
	}

	// Host signals point 9 via shared carrier page + notifyFD; guest sees point 9 immediately.
	srv.hostSignalSyncobj(t, hostSyncID, 9)
	binary.LittleEndian.PutUint64(buf[argOff+16:argOff+24], uint64(math.MaxInt64))
	invokeIoctl(t, task, drm, mem, testIocSyncobjTimelineWait, testAddr(argOff))

	// QUERY(signaled) on aliasH must reflect host-signaled point 9.
	binary.LittleEndian.PutUint32(buf[512:516], aliasH)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(520)))
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 1)
	invokeIoctl(t, task, drm, mem, testIocSyncobjQuery, testAddr(argOff))
	if got := binary.LittleEndian.Uint64(buf[520:528]); got != 9 {
		t.Fatalf("QUERY(signaled after host release) = %d, want 9", got)
	}

	// 6. Timeline monotonicity: when the host has materialized an unsignaled point
	// (point 12) and the guest signals a higher local point (point 15), sigPtr must
	// not advance past 9 until the host signals point 12.
	srv.mu.Lock()
	hostSO := srv.syncobjs[hostSyncID]
	atomic.StoreUint64((*uint64)(unsafe.Pointer(&hostSO.page[0])), 12)
	srv.mu.Unlock()

	binary.LittleEndian.PutUint32(buf[512:516], timelineH)
	binary.LittleEndian.PutUint64(buf[520:528], 15)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(520)))
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 1)
	invokeIoctl(t, task, drm, mem, testIocSyncobjTimelineSignal, testAddr(argOff))

	binary.LittleEndian.PutUint32(buf[512:516], aliasH)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(520)))
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 1)
	invokeIoctl(t, task, drm, mem, testIocSyncobjQuery, testAddr(argOff))
	if got := binary.LittleEndian.Uint64(buf[520:528]); got != 9 {
		t.Fatalf("QUERY(signaled while host point 12 unsignaled) = %d, want 9", got)
	}

	// Once host signals point 12, point 15 becomes signaled monotonically.
	srv.hostSignalSyncobj(t, hostSyncID, 12)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[argOff:argOff+8], uint64(testAddr(512)))
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(520)))
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 1)
	invokeIoctl(t, task, drm, mem, testIocSyncobjQuery, testAddr(argOff))
	if got := binary.LittleEndian.Uint64(buf[520:528]); got != 15 {
		t.Fatalf("QUERY(signaled after host point 12 released) = %d, want 15", got)
	}

	// Cleanup handles cleanly.
	for _, h := range []uint32{tmpBin, aliasH, timelineH} {
		clear(buf[argOff : argOff+64])
		binary.LittleEndian.PutUint32(buf[argOff:argOff+4], h)
		invokeIoctl(t, task, drm, mem, testIocSyncobjDestroy, testAddr(argOff))
	}
}
