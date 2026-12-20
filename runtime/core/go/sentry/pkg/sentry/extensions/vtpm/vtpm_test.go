//go:build linux || android

package vtpm

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/dbusmock"
	"github.com/godbus/dbus/v5"
	"github.com/google/go-tpm/tpm2"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/state"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

type mockTpmServer struct {
	sockPath string

	mu            sync.Mutex
	flushed       []uint32
	snapshotBlob  []byte
	restoredBlobs [][]byte
	transmitCount int
	rejectRestore bool
	nextTransient uint32
}

func startMockTpmServer(t *testing.T, name string, snapBlob []byte) *mockTpmServer {
	t.Helper()
	sockPath := filepath.Join(dbusmock.ShortTempDir(t), name+".sock")
	s := &mockTpmServer{
		sockPath:      sockPath,
		snapshotBlob:  snapBlob,
		nextTransient: 0x80000000,
	}
	dbusmock.Start(t, sockPath, s.handleDbus)
	return s
}

func (s *mockTpmServer) handleDbus(_ *dbusmock.Conn, _, member string, body []any) ([]any, *dbus.Error) {
	switch member {
	case "Transmit":
		cmd, _ := body[0].([]byte)
		return []any{s.handleCommand(cmd)}, nil
	case "Snapshot":
		s.mu.Lock()
		blob := append([]byte(nil), s.snapshotBlob...)
		s.mu.Unlock()
		return []any{blob}, nil
	case "Restore":
		blob, _ := body[0].([]byte)
		s.mu.Lock()
		reject := s.rejectRestore
		if !reject {
			s.restoredBlobs = append(s.restoredBlobs, append([]byte(nil), blob...))
		}
		s.mu.Unlock()
		if reject {
			return nil, dbusmock.ErrnoError(unix.EACCES, "rejected restore")
		}
		return nil, nil
	default:
		return nil, dbusmock.ErrnoError(unix.ENOSYS, "unknown method "+member)
	}
}

func (s *mockTpmServer) handleCommand(cmd []byte) []byte {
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

func buildGetRandomCmd(n uint16) []byte {
	var buf [12]byte
	binary.BigEndian.PutUint16(buf[0:2], uint16(tpm2.TPMSTNoSessions))
	binary.BigEndian.PutUint32(buf[2:6], uint32(len(buf)))
	binary.BigEndian.PutUint32(buf[6:10], uint32(tpm2.TPMCCGetRandom))
	binary.BigEndian.PutUint16(buf[10:12], n)
	return buf[:]
}

func buildHashSequenceStartCmd() []byte {
	// TPM2_HashSequenceStart(auth="", hashAlg=TPM_ALG_SHA256)
	var buf [14]byte
	binary.BigEndian.PutUint16(buf[0:2], uint16(tpm2.TPMSTNoSessions))
	binary.BigEndian.PutUint32(buf[2:6], uint32(len(buf)))
	binary.BigEndian.PutUint32(buf[6:10], uint32(tpm2.TPMCCHashSequenceStart))
	binary.BigEndian.PutUint16(buf[10:12], 0) // empty auth
	binary.BigEndian.PutUint16(buf[12:14], uint16(tpm2.TPMAlgSHA256))
	return buf[:]
}

func findInteropServerBinary() string {
	const rel = "_main/runtime/tpm/rust/tpm_interop_server"
	for _, env := range []string{"TEST_SRCDIR", "RUNFILES_DIR"} {
		if base := os.Getenv(env); base != "" {
			cand := filepath.Join(base, rel)
			if _, err := os.Stat(cand); err == nil {
				return cand
			}
		}
	}
	return ""
}

func startRustTpmInteropServer(t *testing.T, name string) string {
	t.Helper()
	bin := findInteropServerBinary()
	if bin == "" {
		t.Skip("tpm_interop_server runfile not available on this target")
	}
	sockPath := filepath.Join(dbusmock.ShortTempDir(t), name+".sock")
	cmd := exec.Command(bin, sockPath)
	cmd.Stderr = os.Stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatalf("stdin pipe: %v", err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatalf("stdout pipe: %v", err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatalf("start tpm_interop_server: %v", err)
	}
	ready := make(chan string, 1)
	go func() {
		sc := bufio.NewScanner(stdout)
		if sc.Scan() {
			ready <- sc.Text()
		}
		close(ready)
	}()
	t.Cleanup(func() {
		_, _ = io.WriteString(stdin, "QUIT\n")
		_ = stdin.Close()
		_ = cmd.Wait()
	})
	select {
	case line, ok := <-ready:
		if !ok || strings.TrimSpace(line) != "READY" {
			t.Fatalf("unexpected tpm_interop_server banner: %q (ok=%v)", line, ok)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for tpm_interop_server READY")
	}
	return sockPath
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
	srvA := startMockTpmServer(t, "tpm-a", sealedSnap)
	srvB := startMockTpmServer(t, "tpm-b", nil)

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

	// Restore into srvB: afterLoad must reconnect, push sealedSnap over D-Bus, and preserve fd state.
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

	// Restored FD must yield the exact remaining 8 bytes of the pre-checkpoint response.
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
	srvC := startMockTpmServer(t, "tpm-c", nil)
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

func TestRustTpmInteropCheckpointRestore(t *testing.T) {
	sockA := startRustTpmInteropServer(t, "rust-tpm-a")
	sockB := startRustTpmInteropServer(t, "rust-tpm-b")

	devA := NewDevice(sockA)
	devA.rmMajor = 253
	defer devA.Close()

	fdA := &deviceFD{
		dev:     devA,
		isRM:    true,
		handles: make(map[uint32]struct{}),
	}
	ctx := context.Background()

	// Start a real SHA-256 hash sequence on libtpms -> yields a transient handle (0x80xxxxxx).
	seqCmd := buildHashSequenceStartCmd()
	if _, err := fdA.Write(ctx, usermem.BytesIOSequence(seqCmd), vfs.WriteOptions{}); err != nil {
		t.Fatalf("HashSequenceStart Write: %v", err)
	}
	hdr := make([]byte, 10)
	if n, err := fdA.Read(ctx, usermem.BytesIOSequence(hdr), vfs.ReadOptions{}); err != nil || n != 10 {
		t.Fatalf("partial Read(10): n=%d err=%v", n, err)
	}
	if rc := tpm2.TPMRC(binary.BigEndian.Uint32(hdr[6:10])); rc != tpm2.TPMRCSuccess {
		t.Fatalf("HashSequenceStart TPM_RC = %#x, want 0", rc)
	}

	if err := devA.PrepareCheckpoint(); err != nil {
		t.Fatalf("PrepareCheckpoint on real libtpms: %v", err)
	}
	var saved bytes.Buffer
	if _, err := state.Save(ctx, &saved, fdA); err != nil {
		t.Fatalf("state.Save: %v", err)
	}
	devA.ClearCheckpointSnapshot()

	// Leave-running continues serving on Rust server A.
	tailA := make([]byte, 8)
	if n, err := fdA.Read(ctx, usermem.BytesIOSequence(tailA), vfs.ReadOptions{}); err != nil || n != 4 {
		t.Fatalf("leave-running tail Read: n=%d err=%v", n, err)
	}

	// Restore into Rust server B and execute real TPM2_GetRandom(8).
	var restoredDev *Device
	var restoredFD deviceFD
	if _, err := state.Load(WithRestore(ctx, sockB, &restoredDev), bytes.NewReader(saved.Bytes()), &restoredFD); err != nil {
		t.Fatalf("state.Load into Rust server B: %v", err)
	}
	defer restoredDev.Close()

	tailB := make([]byte, 8)
	if n, err := restoredFD.Read(ctx, usermem.BytesIOSequence(tailB), vfs.ReadOptions{}); err != nil || n != 4 {
		t.Fatalf("restored tail Read: n=%d err=%v", n, err)
	}
	if !bytes.Equal(tailB[:4], tailA[:4]) {
		t.Fatalf("restored handle tail mismatch: got %x want %x", tailB[:4], tailA[:4])
	}

	if _, err := restoredFD.Write(ctx, usermem.BytesIOSequence(buildGetRandomCmd(8)), vfs.WriteOptions{}); err != nil {
		t.Fatalf("restored GetRandom Write: %v", err)
	}
	rndResp := make([]byte, 64)
	n, err := restoredFD.Read(ctx, usermem.BytesIOSequence(rndResp), vfs.ReadOptions{})
	if err != nil || n != 10+2+8 {
		t.Fatalf("restored GetRandom Read: n=%d err=%v", n, err)
	}
	if rc := tpm2.TPMRC(binary.BigEndian.Uint32(rndResp[6:10])); rc != tpm2.TPMRCSuccess {
		t.Fatalf("restored GetRandom TPM_RC = %#x, want 0", rc)
	}
	restoredFD.Release(ctx)
}
