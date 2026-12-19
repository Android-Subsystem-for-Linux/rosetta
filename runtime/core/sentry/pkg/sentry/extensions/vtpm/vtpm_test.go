//go:build linux || android

package vtpm

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"path/filepath"
	"sync"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"github.com/google/go-tpm/tpm2"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/state"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

type fakeTpmServer struct {
	sockPath string
	listenFD int

	mu            sync.Mutex
	closed        bool
	flushed       []uint32
	snapshotBlob  []byte
	restoredBlobs [][]byte
	transmitCount int
	rejectRestore bool
	nextTransient uint32
	done          chan struct{}
}

func startFakeTpmServer(t *testing.T, name string, snapBlob []byte) *fakeTpmServer {
	t.Helper()
	sockPath := filepath.Join(t.TempDir(), name+".sock")
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("socket: %v", err)
	}
	if err := unix.Bind(fd, &unix.SockaddrUnix{Name: sockPath}); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("bind: %v", err)
	}
	if err := unix.Listen(fd, 4); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("listen: %v", err)
	}
	s := &fakeTpmServer{
		sockPath:      sockPath,
		listenFD:      fd,
		snapshotBlob:  snapBlob,
		nextTransient: 0x80000000,
		done:          make(chan struct{}),
	}
	go s.acceptLoop()
	t.Cleanup(s.close)
	return s
}

func (s *fakeTpmServer) close() {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	_ = unix.Shutdown(s.listenFD, unix.SHUT_RDWR)
	_ = unix.Close(s.listenFD)
	s.mu.Unlock()
	<-s.done
}

func (s *fakeTpmServer) acceptLoop() {
	defer close(s.done)
	for {
		cfd, _, err := unix.Accept4(s.listenFD, unix.SOCK_CLOEXEC)
		if err != nil {
			return
		}
		go s.serveClient(cfd)
	}
}

func (s *fakeTpmServer) serveClient(fd int) {
	defer func() { _ = unix.Close(fd) }()
	buf := make([]byte, tpmMaxWireSize)
	oob := make([]byte, unix.CmsgSpace(4*4))
	for {
		n, oobn, _, _, err := unix.Recvmsg(fd, buf, oob, unix.MSG_CMSG_CLOEXEC)
		if err != nil || n == 0 {
			return
		}
		fds, _ := hostdev.ParseUnixRights(oob[:oobn], nil)
		if n < tpmReqHdrSize {
			hostdev.CloseFDs(fds)
			return
		}
		opcode := binary.LittleEndian.Uint32(buf[tpmReqOffOpcode:])
		seq := binary.LittleEndian.Uint32(buf[tpmReqOffSeq:])
		plen := binary.LittleEndian.Uint32(buf[tpmReqOffPayloadLen:])
		payload := buf[tpmReqHdrSize:n]

		switch opcode {
		case tpmCmdTransmit:
			hostdev.CloseFDs(fds)
			respBody := s.handleCommand(payload)
			reply := make([]byte, tpmRespHdrSize+len(respBody))
			binary.LittleEndian.PutUint32(reply[tpmRespOffOpcode:], tpmRespOK)
			binary.LittleEndian.PutUint32(reply[tpmRespOffSeq:], seq)
			binary.LittleEndian.PutUint32(reply[tpmRespOffPayloadLen:], uint32(len(respBody)))
			copy(reply[tpmRespHdrSize:], respBody)
			if err := hostdev.SendMsgRights(fd, reply, unix.MSG_NOSIGNAL); err != nil {
				return
			}
		case tpmCmdSnapshot:
			hostdev.CloseFDs(fds)
			s.mu.Lock()
			blob := append([]byte(nil), s.snapshotBlob...)
			s.mu.Unlock()
			mfd, err := writeMemfd(blob)
			if err != nil {
				return
			}
			var reply [tpmRespHdrSize]byte
			binary.LittleEndian.PutUint32(reply[tpmRespOffOpcode:], tpmRespOK)
			binary.LittleEndian.PutUint32(reply[tpmRespOffSeq:], seq)
			binary.LittleEndian.PutUint32(reply[tpmRespOffPayloadLen:], uint32(len(blob)))
			err = hostdev.SendMsgRights(fd, reply[:], unix.MSG_NOSIGNAL, mfd)
			_ = unix.Close(mfd)
			if err != nil {
				return
			}
		case tpmCmdRestore:
			var reply [tpmRespHdrSize]byte
			binary.LittleEndian.PutUint32(reply[tpmRespOffSeq:], seq)
			s.mu.Lock()
			reject := s.rejectRestore
			s.mu.Unlock()
			if reject || len(fds) != 1 {
				hostdev.CloseFDs(fds)
				binary.LittleEndian.PutUint32(reply[tpmRespOffOpcode:], tpmRespErr)
				st := -int32(unix.EACCES)
				binary.LittleEndian.PutUint32(reply[tpmRespOffStatus:], uint32(st))
				_ = hostdev.SendMsgRights(fd, reply[:], unix.MSG_NOSIGNAL)
				continue
			}
			blob, rerr := readExactFD(fds[0], int(plen))
			hostdev.CloseFDs(fds)
			if rerr != nil {
				binary.LittleEndian.PutUint32(reply[tpmRespOffOpcode:], tpmRespErr)
				st := -int32(unix.EIO)
				binary.LittleEndian.PutUint32(reply[tpmRespOffStatus:], uint32(st))
			} else {
				s.mu.Lock()
				s.restoredBlobs = append(s.restoredBlobs, blob)
				s.mu.Unlock()
				binary.LittleEndian.PutUint32(reply[tpmRespOffOpcode:], tpmRespOK)
			}
			if err := hostdev.SendMsgRights(fd, reply[:], unix.MSG_NOSIGNAL); err != nil {
				return
			}
		default:
			hostdev.CloseFDs(fds)
			return
		}
	}
}

func (s *fakeTpmServer) handleCommand(cmd []byte) []byte {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.transmitCount++
	cc := tpm2.TPMCC(binary.BigEndian.Uint32(cmd[6:10]))
	switch cc {
	case tpm2.TPMCCCreatePrimary:
		h := s.nextTransient
		s.nextTransient++
		resp := make([]byte, 18)
		binary.BigEndian.PutUint16(resp[0:2], uint16(tpm2.TPMSTNoSessions))
		binary.BigEndian.PutUint32(resp[2:6], uint32(len(resp)))
		binary.BigEndian.PutUint32(resp[6:10], uint32(tpm2.TPMRCSuccess))
		binary.BigEndian.PutUint32(resp[10:14], h)
		binary.BigEndian.PutUint32(resp[14:18], 0xCAFEBABE)
		return resp
	case tpm2.TPMCCFlushContext:
		h := binary.BigEndian.Uint32(cmd[10:14])
		s.flushed = append(s.flushed, h)
		resp := make([]byte, 10)
		binary.BigEndian.PutUint16(resp[0:2], uint16(tpm2.TPMSTNoSessions))
		binary.BigEndian.PutUint32(resp[2:6], 10)
		binary.BigEndian.PutUint32(resp[6:10], uint32(tpm2.TPMRCSuccess))
		return resp
	default:
		resp := make([]byte, 14)
		binary.BigEndian.PutUint16(resp[0:2], uint16(tpm2.TPMSTNoSessions))
		binary.BigEndian.PutUint32(resp[2:6], 14)
		binary.BigEndian.PutUint32(resp[6:10], uint32(tpm2.TPMRCSuccess))
		binary.BigEndian.PutUint32(resp[10:14], 0x11223344)
		return resp
	}
}

func buildDummyCmd(cc tpm2.TPMCC) []byte {
	var buf [12]byte
	binary.BigEndian.PutUint16(buf[0:2], uint16(tpm2.TPMSTNoSessions))
	binary.BigEndian.PutUint32(buf[2:6], uint32(len(buf)))
	binary.BigEndian.PutUint32(buf[6:10], uint32(cc))
	return buf[:]
}

func TestSysfsLayout(t *testing.T) {
	dev := NewDevice("/tmp/unused.sock")
	dev.rmMajor = 253
	custom := &sys.CustomSysfs{}
	dev.PopulateSysfs(custom)

	tpm0 := custom.Devices["virtual"].Dirs["tpm"].Dirs["tpm0"]
	if got := tpm0.Files["tpm_version_major"]; got != "2\n" {
		t.Fatalf("tpm_version_major = %q, want 2\\n", got)
	}
	if got := custom.DevChar[fmt.Sprintf("%d:%d", RawMajor, RawMinor)]; got != "../../devices/virtual/tpm/tpm0" {
		t.Fatalf("dev/char tpm0 = %q", got)
	}
	if got := custom.DevChar[fmt.Sprintf("253:%d", RMMinor)]; got != "../../devices/virtual/tpmrm/tpmrm0" {
		t.Fatalf("dev/char tpmrm0 = %q", got)
	}
}

func TestRMPartialReadAutoFlushAndStateifyCheckpointRestore(t *testing.T) {
	sealedSnap := []byte("ASLK-sealed-tpm-checkpoint-blob-0123456789")
	srvA := startFakeTpmServer(t, "tpm-a", sealedSnap)
	srvB := startFakeTpmServer(t, "tpm-b", nil)

	devA := NewDevice(srvA.sockPath)
	devA.rmMajor = 253
	defer devA.Close()

	fdA := &deviceFD{
		dev:     devA,
		isRM:    true,
		handles: make(map[uint32]struct{}),
	}
	ctx := context.Background()

	// Write CreatePrimary -> server A returns 18 bytes with handle 0x80000000.
	cmd := buildDummyCmd(tpm2.TPMCCCreatePrimary)
	if n, err := fdA.Write(ctx, usermem.BytesIOSequence(cmd), vfs.WriteOptions{}); err != nil || n != int64(len(cmd)) {
		t.Fatalf("Write: n=%d err=%v", n, err)
	}
	if fdA.Readiness(waiter.ReadableEvents) == 0 {
		t.Fatal("expected ReadableEvents after Write")
	}

	// Read ONLY the first 10-byte TPM header before checkpointing.
	hdr := make([]byte, 10)
	if n, err := fdA.Read(ctx, usermem.BytesIOSequence(hdr), vfs.ReadOptions{}); err != nil || n != 10 {
		t.Fatalf("partial Read(10): n=%d err=%v", n, err)
	}

	// Checkpoint while fdA holds both unread response tail (8 bytes) and handle 0x80000000.
	if err := devA.PrepareCheckpoint(); err != nil {
		t.Fatalf("PrepareCheckpoint: %v", err)
	}
	var saved bytes.Buffer
	if _, err := state.Save(ctx, &saved, fdA); err != nil {
		t.Fatalf("state.Save: %v", err)
	}
	devA.ClearCheckpointSnapshot()

	// Simulate --leave-running: original fdA keeps reading tail and executing commands on srvA.
	tailA := make([]byte, 16)
	if n, err := fdA.Read(ctx, usermem.BytesIOSequence(tailA), vfs.ReadOptions{}); err != nil || n != 8 {
		t.Fatalf("leave-running tail Read: n=%d err=%v", n, err)
	}
	if binary.BigEndian.Uint32(tailA[0:4]) != 0x80000000 {
		t.Fatalf("unexpected handle in tailA: %x", tailA[:4])
	}

	// Restore into srvB: afterLoad must reconnect, push sealedSnap via memfd, and preserve fd state.
	var restoredDev *Device
	restoreCtx := WithRestore(ctx, srvB.sockPath, &restoredDev)
	var restoredFD deviceFD
	if _, err := state.Load(restoreCtx, bytes.NewReader(saved.Bytes()), &restoredFD); err != nil {
		t.Fatalf("state.Load: %v", err)
	}
	if restoredDev == nil || restoredFD.dev != restoredDev {
		t.Fatalf("restored device/FD mismatch: dev=%v fd.dev=%v", restoredDev, restoredFD.dev)
	}
	defer restoredDev.Close()

	srvB.mu.Lock()
	if len(srvB.restoredBlobs) != 1 || !bytes.Equal(srvB.restoredBlobs[0], sealedSnap) {
		srvB.mu.Unlock()
		t.Fatalf("srvB restoredBlobs = %x, want %x", srvB.restoredBlobs, sealedSnap)
	}
	srvB.mu.Unlock()

	// Restored FD must yield the exact remaining 8 bytes of the pre-checkpoint response!
	tailB := make([]byte, 16)
	if n, err := restoredFD.Read(ctx, usermem.BytesIOSequence(tailB), vfs.ReadOptions{}); err != nil || n != 8 {
		t.Fatalf("restored tail Read: n=%d err=%v", n, err)
	}
	if !bytes.Equal(tailB[:8], tailA[:8]) {
		t.Fatalf("restored tail mismatch: got %x want %x", tailB[:8], tailA[:8])
	}

	// Subsequent Write on restored FD must go to srvB.
	if _, err := restoredFD.Write(ctx, usermem.BytesIOSequence(buildDummyCmd(tpm2.TPMCCGetRandom)), vfs.WriteOptions{}); err != nil {
		t.Fatalf("restored Write: %v", err)
	}
	srvB.mu.Lock()
	txCount := srvB.transmitCount
	srvB.mu.Unlock()
	if txCount != 1 {
		t.Fatalf("srvB transmitCount = %d, want 1", txCount)
	}

	// Closing restored RM FD must auto-flush the pre-checkpoint transient handle 0x80000000 on srvB.
	restoredFD.Release(ctx)
	srvB.mu.Lock()
	flushedB := append([]uint32(nil), srvB.flushed...)
	srvB.mu.Unlock()
	if len(flushedB) != 1 || flushedB[0] != 0x80000000 {
		t.Fatalf("srvB flushed handles = %x, want [80000000]", flushedB)
	}

	// Restoring the exact same checkpoint bytes a second time into a third server
	// must also succeed (multi-restore).
	srvC := startFakeTpmServer(t, "tpm-c", nil)
	var restoredDevC *Device
	var restoredFDC deviceFD
	if _, err := state.Load(WithRestore(ctx, srvC.sockPath, &restoredDevC), bytes.NewReader(saved.Bytes()), &restoredFDC); err != nil {
		t.Fatalf("second state.Load (multi-restore): %v", err)
	}
	defer restoredDevC.Close()
	srvC.mu.Lock()
	if len(srvC.restoredBlobs) != 1 || !bytes.Equal(srvC.restoredBlobs[0], sealedSnap) {
		srvC.mu.Unlock()
		t.Fatalf("srvC restoredBlobs = %x, want %x", srvC.restoredBlobs, sealedSnap)
	}
	srvC.mu.Unlock()

	// Restoring without dev.asl.tpm socket in context must fail cleanly.
	var missingFD deviceFD
	if _, err := state.Load(ctx, bytes.NewReader(saved.Bytes()), &missingFD); err == nil {
		t.Fatal("expected state.Load without restore socket to fail")
	}
}
