//go:build linux || android

package boot

import (
	"bytes"
	"encoding/binary"
	"io"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/marshal/primitive"
	"gvisor.dev/gvisor/pkg/memutil"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/host"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/pipefs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/socket/control"
	sentryunix "gvisor.dev/gvisor/pkg/sentry/socket/unix"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func hostRecvMsgWithFD(t *testing.T, connFD int) ([]byte, []int) {
	t.Helper()
	buf := make([]byte, 64)
	oob := make([]byte, unix.CmsgSpace(8*4))
	deadline := time.Now().Add(3 * time.Second)
	for {
		n, oobn, _, _, err := unix.Recvmsg(connFD, buf, oob, unix.MSG_DONTWAIT)
		if err == unix.EAGAIN || err == unix.EWOULDBLOCK {
			if time.Now().After(deadline) {
				t.Fatalf("timed out waiting for host recvmsg")
			}
			time.Sleep(5 * time.Millisecond)
			continue
		}
		if err != nil {
			t.Fatalf("host Recvmsg: %v", err)
		}
		msgs, err := unix.ParseSocketControlMessage(oob[:oobn])
		if err != nil {
			t.Fatalf("ParseSocketControlMessage: %v", err)
		}
		var fds []int
		for _, msg := range msgs {
			got, err := unix.ParseUnixRights(&msg)
			if err != nil {
				t.Fatalf("ParseUnixRights: %v", err)
			}
			fds = append(fds, got...)
		}
		return buf[:n], fds
	}
}

func guestSendFD(t *testing.T, task *kernel.Task, sock *sentryunix.Socket, payload []byte, fdNums ...int32) {
	t.Helper()
	pFDs := make([]primitive.Int32, len(fdNums))
	for i, num := range fdNums {
		pFDs[i] = primitive.Int32(num)
	}
	rights, err := control.NewSCMRights(task, pFDs)
	if err != nil {
		t.Fatalf("NewSCMRights: %v", err)
	}
	cmsgs := socket.ControlMessages{Unix: transport.ControlMessages{Rights: rights}}
	n, serr := sock.SendMsg(task, usermem.BytesIOSequence(payload), nil, 0, false, ktime.Time{}, cmsgs)
	if serr != nil || n != len(payload) {
		cmsgs.Release(task)
		t.Fatalf("guest SendMsg = (%d, %v), want (%d, nil)", n, serr, len(payload))
	}
}

func installGuestFD(t *testing.T, task *kernel.Task, file *vfs.FileDescription) int32 {
	t.Helper()
	num, err := task.NewFDFrom(0, file, kernel.FDFlags{CloseOnExec: true})
	if err != nil {
		t.Fatalf("NewFDFrom: %v", err)
	}
	return num
}

func pollFDReadable(fd int, timeoutMs int) bool {
	pfd := [1]unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}
	n, err := unix.Poll(pfd[:], timeoutMs)
	return err == nil && n > 0 && pfd[0].Revents&unix.POLLIN != 0
}

func TestDecorfsHostUDSSCMRightsAllKinds(t *testing.T) {
	srv := startMockKumquatServer(t)
	rootfs := t.TempDir()
	hostSockDir := t.TempDir()
	hostSockPath := filepath.Join(hostSockDir, "wayland-0")

	listenFD, err := unix.Socket(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK, 0)
	if err != nil {
		t.Fatalf("host socket: %v", err)
	}
	defer func() { _ = unix.Close(listenFD) }()
	if err := unix.Bind(listenFD, &unix.SockaddrUnix{Name: hostSockPath}); err != nil {
		t.Fatalf("host bind: %v", err)
	}
	if err := unix.Listen(listenFD, 4); err != nil {
		t.Fatalf("host listen: %v", err)
	}
	if err := os.Chmod(hostSockPath, 0o666); err != nil {
		t.Fatalf("chmod socket: %v", err)
	}

	spec := &specs.Spec{
		Version: "1.0.2",
		Root:    &specs.Root{Path: rootfs},
		Process: &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
		Annotations: map[string]string{
			"dev.gvisor.flag.host-uds":   "open",
			"dev.rosetta.virtgpu.socket": srv.sockPath,
		},
		Mounts: []specs.Mount{
			{Destination: "/dev", Type: "tmpfs"},
			{Destination: "/display/sock", Type: "bind", Source: hostSockDir, Options: []string{"bind", "ro"}},
			{Destination: "/display/runtime", Type: "tmpfs", Source: "tmpfs", Options: []string{"nosuid", "nodev", "mode=0700"}},
		},
	}
	r, err := New(bootProbePlatform{}, spec, 1, nil, assets.New(nil), t.TempDir(), Sources{
		Root: []decorfs.MountOptions{{Source: rootfs}},
		Binds: []decorfs.MountOptions{
			{Source: hostSockDir, ReadOnly: true, HostUDS: "open"},
		},
	})
	if err != nil {
		t.Fatalf("boot.New: %v", err)
	}
	defer r.Close()
	if err := r.Stage("scm-rights-test", bootProbeStdio(t)); err != nil {
		t.Fatalf("Stage: %v", err)
	}

	ctx := r.Kernel.SupervisorContext()
	vfsObj := r.Kernel.VFS()
	root := r.rootMount.Root(ctx)
	defer root.DecRef(ctx)
	task := newVirtgpuTestTask(t, r, ctx, root)

	// Connect guest AF_UNIX SOCK_STREAM socket to /mnt/asl/display/sock/wayland-0.
	ep := transport.NewConnectioned(task, linux.SOCK_STREAM, r.Kernel)
	sockFD, serr := sentryunix.NewSockfsFile(task, ep, linux.SOCK_STREAM)
	if serr != nil {
		t.Fatalf("NewSockfsFile: %v", serr)
	}
	defer sockFD.DecRef(task)
	sock := sockFD.Impl().(*sentryunix.Socket)

	var sa [110]byte
	binary.LittleEndian.PutUint16(sa[0:2], linux.AF_UNIX)
	guestSockPath := "/display/sock/wayland-0"
	copy(sa[2:], guestSockPath)
	if serr := sock.Connect(task, sa[:2+len(guestSockPath)+1], true); serr != nil {
		t.Fatalf("guest Connect: %v", serr)
	}

	var hostConnFD int
	deadline := time.Now().Add(3 * time.Second)
	for {
		fd, _, err := unix.Accept4(listenFD, unix.SOCK_CLOEXEC|unix.SOCK_NONBLOCK)
		if err == unix.EAGAIN || err == unix.EWOULDBLOCK {
			if time.Now().After(deadline) {
				t.Fatal("timed out waiting for host accept")
			}
			time.Sleep(5 * time.Millisecond)
			continue
		}
		if err != nil {
			t.Fatalf("host accept: %v", err)
		}
		hostConnFD = fd
		break
	}
	defer func() { _ = unix.Close(hostConnFD) }()

	// 1. 2D wl_shm: memfd_create + data + F_SEAL_SHRINK -> host mmap + live guest update.
	memfdFile, err := tmpfs.NewMemfd(task, task.Credentials(), r.Kernel.ShmMount(), true, "wl-shm")
	if err != nil {
		t.Fatalf("NewMemfd: %v", err)
	}
	defer memfdFile.DecRef(task)
	initPixels := []byte{0x11, 0x22, 0x33, 0xff}
	if _, err := memfdFile.Write(task, usermem.BytesIOSequence(initPixels), vfs.WriteOptions{}); err != nil {
		t.Fatalf("memfd write: %v", err)
	}
	if err := tmpfs.AddSeals(memfdFile, linux.F_SEAL_SHRINK); err != nil {
		t.Fatalf("AddSeals: %v", err)
	}
	memfdNum := installGuestFD(t, task, memfdFile)
	guestSendFD(t, task, sock, []byte("shm"), memfdNum)
	payload, fds := hostRecvMsgWithFD(t, hostConnFD)
	if string(payload) != "shm" || len(fds) != 1 {
		t.Fatalf("shm recv = (%q, %v)", payload, fds)
	}
	hostShmFD := fds[0]
	defer func() { _ = unix.Close(hostShmFD) }()
	seals, err := unix.FcntlInt(uintptr(hostShmFD), linux.F_GET_SEALS, 0)
	if err != nil || seals&linux.F_SEAL_SHRINK == 0 {
		t.Fatalf("host shm seals = %#x, err=%v, want F_SEAL_SHRINK", seals, err)
	}
	mapped, err := unix.Mmap(hostShmFD, 0, 4096, unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		t.Fatalf("host mmap shm: %v", err)
	}
	defer func() { _ = unix.Munmap(mapped) }()
	if !bytes.Equal(mapped[:4], initPixels) {
		t.Fatalf("host mmap initial = %x, want %x", mapped[:4], initPixels)
	}
	updatedPixels := []byte{0xaa, 0xbb, 0xcc, 0xdd}
	if _, err := memfdFile.PWrite(task, usermem.BytesIOSequence(updatedPixels), 0, vfs.WriteOptions{}); err != nil {
		t.Fatalf("memfd pwrite after promote: %v", err)
	}
	if !bytes.Equal(mapped[:4], updatedPixels) {
		t.Fatalf("host mmap after guest update = %x, want %x", mapped[:4], updatedPixels)
	}

	// 2. 3D dmabufFD & explicit syncFileFD (single + merged).
	renderPop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/dri/renderD128")}
	drmFD, err := vfsObj.OpenAt(ctx, r.SetupCreds, renderPop, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open renderD128: %v", err)
	}
	defer drmFD.DecRef(ctx)
	mem := &usermem.BytesIO{Bytes: make([]byte, 4096)}
	buf := mem.Bytes
	const argOff = 64
	// CONTEXT_INIT(capset=8)
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint64(buf[700:708], 1) // CAPSET_ID
	binary.LittleEndian.PutUint64(buf[708:716], 8)
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 1)
	binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(700)))
	invokeIoctl(t, task, drmFD, mem, testIocVirtgpuCtxInit, testAddr(argOff))
	// RESOURCE_CREATE -> PRIME_HANDLE_TO_FD
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff+12:argOff+16], 64)
	binary.LittleEndian.PutUint32(buf[argOff+16:argOff+20], 1)
	binary.LittleEndian.PutUint32(buf[argOff+48:argOff+52], 4096)
	invokeIoctl(t, task, drmFD, mem, testIocVirtgpuResCreate, testAddr(argOff))
	boHandle := binary.LittleEndian.Uint32(buf[argOff+40 : argOff+44])
	resHandle := binary.LittleEndian.Uint32(buf[argOff+44 : argOff+48])
	clear(buf[argOff : argOff+64])
	binary.LittleEndian.PutUint32(buf[argOff:argOff+4], boHandle)
	binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 0o2000000) // DRM_CLOEXEC
	invokeIoctl(t, task, drmFD, mem, testIocPrimeHandleToFD, testAddr(argOff))
	dmabufNum := int32(binary.LittleEndian.Uint32(buf[argOff+8 : argOff+12]))

	guestSendFD(t, task, sock, []byte("dma"), dmabufNum)
	payload, fds = hostRecvMsgWithFD(t, hostConnFD)
	if string(payload) != "dma" || len(fds) != 1 {
		t.Fatalf("dmabuf recv = (%q, %v)", payload, fds)
	}
	var gotSt, wantSt unix.Stat_t
	if err := unix.Fstat(fds[0], &gotSt); err != nil {
		t.Fatalf("fstat received dmabuf: %v", err)
	}
	_ = unix.Close(fds[0])
	srv.mu.Lock()
	hostOrigFD := srv.memfds[resHandle]
	srv.mu.Unlock()
	if err := unix.Fstat(hostOrigFD, &wantSt); err != nil {
		t.Fatalf("fstat kumquat memfd: %v", err)
	}
	if gotSt.Dev != wantSt.Dev || gotSt.Ino != wantSt.Ino {
		t.Fatalf("dmabuf (dev,ino)=(%d,%d), want (%d,%d)", gotSt.Dev, gotSt.Ino, wantSt.Dev, wantSt.Ino)
	}

	// Create two fences via EXECBUFFER and test single-fence and merged sync_file export.
	copy(buf[800:], []byte{0xde, 0xad, 0xbe, 0xef})
	makeFence := func() int32 {
		clear(buf[argOff : argOff+64])
		binary.LittleEndian.PutUint32(buf[argOff:argOff+4], 2) // EXECBUF_FENCE_FD_OUT
		binary.LittleEndian.PutUint32(buf[argOff+4:argOff+8], 4)
		binary.LittleEndian.PutUint64(buf[argOff+8:argOff+16], uint64(testAddr(800)))
		invokeIoctl(t, task, drmFD, mem, testIocVirtgpuExecbuf, testAddr(argOff))
		return int32(binary.LittleEndian.Uint32(buf[argOff+28 : argOff+32]))
	}
	fence1Num := makeFence()
	fence2Num := makeFence()
	fence1File := task.GetFile(fence1Num)
	defer fence1File.DecRef(task)

	// Merge fence1 + fence2 into a single sync_file.
	clear(buf[argOff : argOff+64])
	copy(buf[argOff:argOff+6], "merge2")
	binary.LittleEndian.PutUint32(buf[argOff+32:argOff+36], uint32(fence2Num))
	invokeIoctl(t, task, fence1File, mem, testIocSyncMerge, hostarch.Addr(argOff))
	mergedNum := int32(binary.LittleEndian.Uint32(buf[argOff+36 : argOff+40]))

	guestSendFD(t, task, sock, []byte("f1"), fence1Num)
	_, fds = hostRecvMsgWithFD(t, hostConnFD)
	hostFence1 := fds[0]
	defer func() { _ = unix.Close(hostFence1) }()

	guestSendFD(t, task, sock, []byte("fm"), mergedNum)
	_, fds = hostRecvMsgWithFD(t, hostConnFD)
	hostMerged := fds[0]
	defer func() { _ = unix.Close(hostMerged) }()

	if pollFDReadable(hostFence1, 0) || pollFDReadable(hostMerged, 0) {
		t.Fatal("unsignaled fences reported POLLIN prematurely")
	}
	// Signal fence2 first: merged still waits on fence1.
	srv.signalLatestFence(t)
	if pollFDReadable(hostMerged, 20) {
		t.Fatal("merged fence signaled after only 1 of 2 fences")
	}
	// Signal fence1 (first entry in pendingFences).
	srv.mu.Lock()
	efd0 := srv.pendingFences[0]
	srv.mu.Unlock()
	var one [8]byte
	one[0] = 1
	if _, err := unix.Write(efd0, one[:]); err != nil {
		t.Fatalf("signal fence1: %v", err)
	}
	if !pollFDReadable(hostFence1, 1000) {
		t.Fatal("host single fence did not become POLLIN")
	}
	if !pollFDReadable(hostMerged, 1000) {
		t.Fatal("host merged fence did not become POLLIN")
	}
	// Host closes single fence without reading -> guest SYNC_IOC_FILE_INFO still sees status=1.
	_ = unix.Close(hostFence1)
	hostFence1 = -1
	clear(buf[argOff : argOff+64])
	invokeIoctl(t, task, fence1File, mem, testIocSyncFileInfo, hostarch.Addr(argOff))
	if status := binary.LittleEndian.Uint32(buf[argOff+32 : argOff+36]); status != 1 {
		t.Fatalf("guest fence1 status after host close = %d, want 1", status)
	}

	// 3. Clipboard pipes: host -> guest (including small write on nearly-full pipe + 256 KiB payload)
	// and guest -> host (256 KiB payload).
	gRead, gWrite, err := pipefs.NewConnectedPipeFDs(task, r.Kernel.PipeMount(), 0)
	if err != nil {
		t.Fatalf("NewConnectedPipeFDs: %v", err)
	}
	defer gRead.DecRef(task)
	gWriteNum := installGuestFD(t, task, gWrite)
	gWrite.DecRef(task)
	guestSendFD(t, task, sock, []byte("pw"), gWriteNum)
	// Guest drops its own write FD so EOF propagates solely from the host bridge.
	if removed := task.FDTable().Remove(task, gWriteNum); removed != nil {
		removed.DecRef(task)
	}
	_, fds = hostRecvMsgWithFD(t, hostConnFD)
	hostWritePipe := fds[0]

	bigData := bytes.Repeat([]byte("WaylandClipboardTest0123456789AB"), 8192) // 256 KiB
	go func() {
		// Write small chunks first (including <= 4096 B) then bulk payload.
		rem := bigData
		for len(rem) > 0 {
			chunk := min(len(rem), 1500)
			n, err := unix.Write(hostWritePipe, rem[:chunk])
			if err == unix.EAGAIN || err == unix.EWOULDBLOCK {
				time.Sleep(time.Millisecond)
				continue
			}
			if err != nil {
				return
			}
			rem = rem[n:]
		}
		_ = unix.Close(hostWritePipe)
	}()
	var gotBuf bytes.Buffer
	tmp := make([]byte, 8192)
	readDeadline := time.Now().Add(5 * time.Second)
	for {
		n, err := gRead.Read(task, usermem.BytesIOSequence(tmp), vfs.ReadOptions{})
		if n > 0 {
			gotBuf.Write(tmp[:n])
		}
		if err == io.EOF {
			break
		}
		if err != nil {
			if time.Now().After(readDeadline) {
				t.Fatalf("host->guest pipe read timed out after %d bytes: %v", gotBuf.Len(), err)
			}
			time.Sleep(2 * time.Millisecond)
		}
	}
	if !bytes.Equal(gotBuf.Bytes(), bigData) {
		t.Fatalf("host->guest pipe got %d bytes, want %d", gotBuf.Len(), len(bigData))
	}

	// Guest -> host pipe.
	gRead2, gWrite2, err := pipefs.NewConnectedPipeFDs(task, r.Kernel.PipeMount(), 0)
	if err != nil {
		t.Fatalf("NewConnectedPipeFDs 2: %v", err)
	}
	gRead2Num := installGuestFD(t, task, gRead2)
	gRead2.DecRef(task)
	guestSendFD(t, task, sock, []byte("pr"), gRead2Num)
	if removed := task.FDTable().Remove(task, gRead2Num); removed != nil {
		removed.DecRef(task)
	}
	_, fds = hostRecvMsgWithFD(t, hostConnFD)
	hostReadPipe := fds[0]
	defer func() { _ = unix.Close(hostReadPipe) }()

	go func() {
		rem := bigData
		for len(rem) > 0 {
			n, err := gWrite2.Write(task, usermem.BytesIOSequence(rem), vfs.WriteOptions{})
			if n > 0 {
				rem = rem[n:]
				continue
			}
			if err != nil {
				time.Sleep(time.Millisecond)
			}
		}
		gWrite2.DecRef(task)
	}()
	var hostGot bytes.Buffer
	hostDeadline := time.Now().Add(5 * time.Second)
	for {
		n, err := unix.Read(hostReadPipe, tmp)
		if n > 0 {
			hostGot.Write(tmp[:n])
			continue
		}
		if err == nil {
			break
		}
		if err == unix.EAGAIN || err == unix.EWOULDBLOCK {
			if time.Now().After(hostDeadline) {
				t.Fatalf("guest->host pipe timed out after %d bytes", hostGot.Len())
			}
			time.Sleep(2 * time.Millisecond)
			continue
		}
		t.Fatalf("host pipe read: %v", err)
	}
	if !bytes.Equal(hostGot.Bytes(), bigData) {
		t.Fatalf("guest->host pipe got %d bytes, want %d", hostGot.Len(), len(bigData))
	}

	// 4. Host -> guest F_SEAL_WRITE O_RDWR memfd (e.g. keymap / dmabuf format_table):
	// read-only MAP_PRIVATE + MapInternal must succeed without EPERM while writable MAP_SHARED fails with EPERM.
	sealedFD, err := memutil.CreateMemFD("host-keymap", linux.MFD_CLOEXEC|linux.MFD_ALLOW_SEALING)
	if err != nil {
		t.Fatalf("CreateMemFD: %v", err)
	}
	keymapData := []byte("xkb_keymap { xkb_keycodes {}; };")
	if _, err := unix.Write(sealedFD, keymapData); err != nil {
		_ = unix.Close(sealedFD)
		t.Fatalf("write sealed memfd: %v", err)
	}
	if _, err := unix.FcntlInt(uintptr(sealedFD), linux.F_ADD_SEALS, linux.F_SEAL_SHRINK|linux.F_SEAL_GROW|linux.F_SEAL_WRITE); err != nil {
		_ = unix.Close(sealedFD)
		t.Fatalf("F_ADD_SEALS: %v", err)
	}
	oob := unix.UnixRights(sealedFD)
	if err := unix.Sendmsg(hostConnFD, []byte("km"), oob, nil, 0); err != nil {
		_ = unix.Close(sealedFD)
		t.Fatalf("host Sendmsg sealed memfd: %v", err)
	}
	_ = unix.Close(sealedFD)

	recvBuf := make([]byte, 16)
	var recvCtrl socket.ControlMessages
	recvDeadline := time.Now().Add(3 * time.Second)
	for {
		n, _, _, _, cmsgs, serr := sock.RecvMsg(task, usermem.BytesIOSequence(recvBuf), linux.MSG_DONTWAIT, false, ktime.Time{}, false, 64)
		if serr != nil {
			if serr.ToError() == unix.EAGAIN && time.Now().Before(recvDeadline) {
				time.Sleep(5 * time.Millisecond)
				continue
			}
			t.Fatalf("guest RecvMsg sealed memfd: %v", serr)
		}
		if n != 2 || string(recvBuf[:2]) != "km" {
			t.Fatalf("guest RecvMsg payload = %q, want km", recvBuf[:n])
		}
		recvCtrl = cmsgs
		break
	}
	defer recvCtrl.Release(task)
	rights, ok := recvCtrl.Unix.Rights.(*transport.SCMRights)
	if !ok {
		t.Fatalf("guest received rights = %T, want *transport.SCMRights", recvCtrl.Unix.Rights)
	}
	if len(rights.FDs) != 1 {
		t.Fatalf("guest received %d host FDs, want 1", len(rights.FDs))
	}
	importedFD := rights.FDs[0]
	rights.FDs = nil
	guestKeymap, err := host.NewFD(task, r.Kernel.HostMount(), importedFD, &host.NewFDOptions{})
	if err != nil {
		_ = unix.Close(importedFD)
		t.Fatalf("host.NewFD(sealed memfd): %v", err)
	}
	defer guestKeymap.DecRef(task)
	var rwOpts memmap.MMapOpts
	rwOpts.Length = uint64(hostarch.PageSize)
	rwOpts.Perms = hostarch.ReadWrite
	rwOpts.MaxPerms = hostarch.ReadWrite
	if err := guestKeymap.ConfigureMMap(task, &rwOpts); !linuxerr.Equals(linuxerr.EPERM, err) {
		t.Fatalf("writable MAP_SHARED on F_SEAL_WRITE memfd err = %v, want EPERM", err)
	}
	var roOpts memmap.MMapOpts
	roOpts.Length = uint64(hostarch.PageSize)
	roOpts.Private = true
	roOpts.Perms = hostarch.Read
	roOpts.MaxPerms = hostarch.Read
	if err := guestKeymap.ConfigureMMap(task, &roOpts); err != nil {
		t.Fatalf("read-only MAP_PRIVATE ConfigureMMap err = %v", err)
	}
	mr := memmap.MappableRange{Start: 0, End: uint64(hostarch.PageSize)}
	ts, err := roOpts.Mappable.Translate(task, mr, mr, hostarch.Read)
	if err != nil || len(ts) == 0 {
		t.Fatalf("Translate sealed memfd = (%v, %v)", ts, err)
	}
	ims, err := ts[0].File.MapInternal(memmap.FileRange{Start: 0, End: uint64(len(keymapData))}, hostarch.Read)
	if err != nil {
		t.Fatalf("MapInternal(Read) on F_SEAL_WRITE host memfd failed: %v", err)
	}
	readBack := make([]byte, len(keymapData))
	if _, err := safemem.CopySeq(safemem.BlockSeqOf(safemem.BlockFromSafeSlice(readBack)), ims); err != nil {
		t.Fatalf("CopySeq sealed memfd: %v", err)
	}
	if !bytes.Equal(readBack, keymapData) {
		t.Fatalf("sealed memfd bytes = %q, want %q", readBack, keymapData)
	}
}
