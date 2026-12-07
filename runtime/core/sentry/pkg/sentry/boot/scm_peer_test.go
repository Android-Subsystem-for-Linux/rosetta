//go:build linux || android

package boot

import (
	"bytes"
	"encoding/binary"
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
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/memutil"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/host"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/socket/control"
	sentryunix "gvisor.dev/gvisor/pkg/sentry/socket/unix"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func TestDecorfsHostUDSPeerCredsEventFD(t *testing.T) {
	rootfs := t.TempDir()
	hostSockDir := t.TempDir()
	hostSockPath := filepath.Join(hostSockDir, "s")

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
			"dev.gvisor.flag.host-uds": "open",
		},
		Mounts: []specs.Mount{
			{Destination: "/host/sock", Type: "bind", Source: hostSockDir, Options: []string{"bind", "ro"}},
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
	if err := r.Stage("scm-peer-test", bootProbeStdio(t)); err != nil {
		t.Fatalf("Stage: %v", err)
	}

	ctx := r.Kernel.SupervisorContext()
	root := r.rootMount.Root(ctx)
	defer root.DecRef(ctx)
	task := newVirtgpuTestTask(t, r, ctx, root)

	ep := transport.NewConnectioned(task, linux.SOCK_STREAM, r.Kernel)
	sockFD, serr := sentryunix.NewSockfsFile(task, ep, linux.SOCK_STREAM)
	if serr != nil {
		t.Fatalf("NewSockfsFile: %v", serr)
	}
	defer sockFD.DecRef(task)
	sock := sockFD.Impl().(*sentryunix.Socket)

	var sa [110]byte
	binary.LittleEndian.PutUint16(sa[0:2], linux.AF_UNIX)
	guestSockPath := "/host/sock/s"
	copy(sa[2:], guestSockPath)
	if serr := sock.Connect(task, sa[:2+len(guestSockPath)+1], true); serr != nil {
		t.Fatalf("guest Connect: %v", serr)
	}
	sock.Endpoint().SocketOptions().SetPassCred(true)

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

	// Host creates a writable memfd and a blocking eventfd (no EFD_NONBLOCK)
	// matching PulseAudio's srbchannel setup, then sends both over the socket.
	rwMemFD, err := memutil.CreateMemFD("host-rw-shm", linux.MFD_CLOEXEC|linux.MFD_ALLOW_SEALING)
	if err != nil {
		t.Fatalf("CreateMemFD: %v", err)
	}
	defer func() { _ = unix.Close(rwMemFD) }()
	if err := unix.Ftruncate(rwMemFD, int64(hostarch.PageSize)); err != nil {
		t.Fatalf("Ftruncate memfd: %v", err)
	}
	hostMap, err := unix.Mmap(rwMemFD, 0, int(hostarch.PageSize), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		t.Fatalf("host Mmap rw memfd: %v", err)
	}
	defer func() { _ = unix.Munmap(hostMap) }()
	copy(hostMap[:4], []byte("ring"))

	hostEfd, err := unix.Eventfd(0, unix.EFD_CLOEXEC)
	if err != nil {
		t.Fatalf("Eventfd: %v", err)
	}
	defer func() { _ = unix.Close(hostEfd) }()

	oob := unix.UnixRights(rwMemFD, hostEfd)
	if err := unix.Sendmsg(hostConnFD, []byte("ok"), oob, nil, 0); err != nil {
		t.Fatalf("host Sendmsg: %v", err)
	}

	recvBuf := make([]byte, 16)
	var recvCtrl socket.ControlMessages
	recvDeadline := time.Now().Add(3 * time.Second)
	for {
		n, _, _, _, cmsgs, serr := sock.RecvMsg(task, usermem.BytesIOSequence(recvBuf), linux.MSG_DONTWAIT, false, ktime.Time{}, false, 128)
		if serr != nil {
			if serr.ToError() == unix.EAGAIN && time.Now().Before(recvDeadline) {
				time.Sleep(5 * time.Millisecond)
				continue
			}
			t.Fatalf("guest RecvMsg: %v", serr)
		}
		if n != 2 || string(recvBuf[:2]) != "ok" {
			t.Fatalf("guest RecvMsg payload = %q, want ok", recvBuf[:n])
		}
		recvCtrl = cmsgs
		break
	}
	defer recvCtrl.Release(task)

	// 1. Same-UID host peer exposes the connecting guest's UID/GID with pid=0.
	scmCreds, ok := recvCtrl.Unix.Credentials.(control.SCMCredentials)
	if !ok || scmCreds == nil {
		t.Fatalf("guest received credentials = %T, want non-nil control.SCMCredentials", recvCtrl.Unix.Credentials)
	}
	gotPID, gotUID, gotGID := scmCreds.Credentials(task)
	wantUID := task.Credentials().EffectiveKUID.In(task.UserNamespace()).OrOverflow()
	wantGID := task.Credentials().EffectiveKGID.In(task.UserNamespace()).OrOverflow()
	if gotPID != 0 || gotUID != wantUID || gotGID != wantGID {
		t.Fatalf("peer creds = (pid=%d, uid=%d, gid=%d), want (0, %d, %d)", gotPID, gotUID, gotGID, wantUID, wantGID)
	}

	rights, ok := recvCtrl.Unix.Rights.(*transport.SCMRights)
	if !ok || len(rights.FDs) != 2 {
		t.Fatalf("guest received rights = (%T, %v), want 2 host FDs", recvCtrl.Unix.Rights, recvCtrl.Unix.Rights)
	}
	importedMemFD, importedEfd := rights.FDs[0], rights.FDs[1]
	rights.FDs = nil

	// 2. Host writable memfd supports writable MAP_SHARED updates visible on host.
	guestMem, err := host.NewFD(task, r.Kernel.HostMount(), importedMemFD, &host.NewFDOptions{})
	if err != nil {
		_ = unix.Close(importedMemFD)
		_ = unix.Close(importedEfd)
		t.Fatalf("host.NewFD(rw memfd): %v", err)
	}
	defer guestMem.DecRef(task)
	var rwOpts memmap.MMapOpts
	rwOpts.Length = uint64(hostarch.PageSize)
	rwOpts.Perms = hostarch.ReadWrite
	rwOpts.MaxPerms = hostarch.ReadWrite
	if err := guestMem.ConfigureMMap(task, &rwOpts); err != nil {
		t.Fatalf("writable MAP_SHARED ConfigureMMap err = %v", err)
	}
	mr := memmap.MappableRange{Start: 0, End: uint64(hostarch.PageSize)}
	ts, err := rwOpts.Mappable.Translate(task, mr, mr, hostarch.ReadWrite)
	if err != nil || len(ts) == 0 {
		t.Fatalf("Translate rw memfd = (%v, %v)", ts, err)
	}
	ims, err := ts[0].File.MapInternal(memmap.FileRange{Start: 0, End: 8}, hostarch.ReadWrite)
	if err != nil {
		t.Fatalf("MapInternal(ReadWrite) rw memfd: %v", err)
	}
	gotHead := make([]byte, 4)
	if _, err := safemem.CopySeq(safemem.BlockSeqOf(safemem.BlockFromSafeSlice(gotHead)), ims.TakeFirst(4)); err != nil {
		t.Fatalf("CopySeq read rw memfd: %v", err)
	}
	if !bytes.Equal(gotHead, []byte("ring")) {
		t.Fatalf("rw memfd read = %q, want ring", gotHead)
	}
	if _, err := safemem.CopySeq(ims.TakeFirst(4), safemem.BlockSeqOf(safemem.BlockFromSafeSlice([]byte("pong")))); err != nil {
		t.Fatalf("CopySeq write rw memfd: %v", err)
	}
	if !bytes.Equal(hostMap[:4], []byte("pong")) {
		t.Fatalf("host memfd after guest write = %q, want pong", hostMap[:4])
	}

	// 3. Imported blocking host eventfd keeps host O_NONBLOCK clear, returns
	// ErrWouldBlock when empty instead of blocking in the sentry, and transfers
	// signals bidirectionally.
	guestEfd, err := host.NewFD(task, r.Kernel.HostMount(), importedEfd, &host.NewFDOptions{})
	if err != nil {
		_ = unix.Close(importedEfd)
		t.Fatalf("host.NewFD(eventfd): %v", err)
	}
	defer guestEfd.DecRef(task)
	hostFlags, err := unix.FcntlInt(uintptr(hostEfd), unix.F_GETFL, 0)
	if err != nil {
		t.Fatalf("F_GETFL host eventfd: %v", err)
	}
	if hostFlags&unix.O_NONBLOCK != 0 {
		t.Fatalf("host eventfd flags = %#x, must not set O_NONBLOCK on shared open file description", hostFlags)
	}

	var efdBuf [8]byte
	if _, err := guestEfd.Read(task, usermem.BytesIOSequence(efdBuf[:]), vfs.ReadOptions{}); !linuxerr.Equals(linuxerr.ErrWouldBlock, err) {
		t.Fatalf("empty imported eventfd Read err = %v, want ErrWouldBlock", err)
	}
	binary.LittleEndian.PutUint64(efdBuf[:], 1)
	if _, err := unix.Write(hostEfd, efdBuf[:]); err != nil {
		t.Fatalf("host write eventfd: %v", err)
	}
	clear(efdBuf[:])
	if n, err := guestEfd.Read(task, usermem.BytesIOSequence(efdBuf[:]), vfs.ReadOptions{}); err != nil || n != 8 {
		t.Fatalf("guest eventfd Read = (%d, %v), want (8, nil)", n, err)
	}
	if got := binary.LittleEndian.Uint64(efdBuf[:]); got != 1 {
		t.Fatalf("guest eventfd val = %d, want 1", got)
	}
	binary.LittleEndian.PutUint64(efdBuf[:], 2)
	if n, err := guestEfd.Write(task, usermem.BytesIOSequence(efdBuf[:]), vfs.WriteOptions{}); err != nil || n != 8 {
		t.Fatalf("guest eventfd Write = (%d, %v), want (8, nil)", n, err)
	}
	clear(efdBuf[:])
	if n, err := unix.Read(hostEfd, efdBuf[:]); err != nil || n != 8 {
		t.Fatalf("host eventfd Read = (%d, %v), want (8, nil)", n, err)
	}
	if got := binary.LittleEndian.Uint64(efdBuf[:]); got != 2 {
		t.Fatalf("host eventfd val = %d, want 2", got)
	}
}
