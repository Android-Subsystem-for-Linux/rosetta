//go:build linux || android

package boot

import (
	"bytes"
	"encoding/binary"
	"math"
	"testing"
	"time"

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
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func TestDecorfsHostUDSPeerCredsEventFD(t *testing.T) {
	r, _, _, task, sock, hostConnFD := connectHostStreamUDS(t, "scm-peer-test", "s", "/host/sock", nil, nil)
	sock.Endpoint().SocketOptions().SetPassCred(true)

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

	// Overflowing val > 1 on a blocking imported eventfd must return
	// ErrWouldBlock instead of blocking the sentry goroutine even though
	// POLLOUT still reports room for +1.
	binary.LittleEndian.PutUint64(efdBuf[:], math.MaxUint64-2)
	if n, err := guestEfd.Write(task, usermem.BytesIOSequence(efdBuf[:]), vfs.WriteOptions{}); err != nil || n != 8 {
		t.Fatalf("guest eventfd Write(MaxUint64-2) = (%d, %v), want (8, nil)", n, err)
	}
	binary.LittleEndian.PutUint64(efdBuf[:], 2)
	if _, err := guestEfd.Write(task, usermem.BytesIOSequence(efdBuf[:]), vfs.WriteOptions{}); !linuxerr.Equals(linuxerr.ErrWouldBlock, err) {
		t.Fatalf("overflowing guest eventfd Write(2) err = %v, want ErrWouldBlock", err)
	}
	binary.LittleEndian.PutUint64(efdBuf[:], 1)
	if n, err := guestEfd.Write(task, usermem.BytesIOSequence(efdBuf[:]), vfs.WriteOptions{}); err != nil || n != 8 {
		t.Fatalf("guest eventfd Write(1) to cap = (%d, %v), want (8, nil)", n, err)
	}
	if _, err := guestEfd.Write(task, usermem.BytesIOSequence(efdBuf[:]), vfs.WriteOptions{}); !linuxerr.Equals(linuxerr.ErrWouldBlock, err) {
		t.Fatalf("full guest eventfd Write(1) err = %v, want ErrWouldBlock", err)
	}
	clear(efdBuf[:])
	if n, err := unix.Read(hostEfd, efdBuf[:]); err != nil || n != 8 {
		t.Fatalf("host eventfd drain Read = (%d, %v), want (8, nil)", n, err)
	}
	if got := binary.LittleEndian.Uint64(efdBuf[:]); got != math.MaxUint64-1 {
		t.Fatalf("host eventfd drained val = %d, want %d", got, uint64(math.MaxUint64-1))
	}
}
