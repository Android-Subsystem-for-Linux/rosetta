//go:build linux

package interop_test

import (
	"bytes"
	"encoding/binary"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot/boottest"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/vtpm"
	"github.com/google/go-tpm/tpm2"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/dev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/state"
	"gvisor.dev/gvisor/pkg/usermem"
)

const tpmInteropRunfile = "_main/runtime/tpm/rust/tpm_interop_server"

func buildHashSequenceStartCmd() []byte {
	var buf [14]byte
	binary.BigEndian.PutUint16(buf[0:2], uint16(tpm2.TPMSTNoSessions))
	binary.BigEndian.PutUint32(buf[2:6], uint32(len(buf)))
	binary.BigEndian.PutUint32(buf[6:10], uint32(tpm2.TPMCCHashSequenceStart))
	binary.BigEndian.PutUint16(buf[10:12], 0)
	binary.BigEndian.PutUint16(buf[12:14], uint16(tpm2.TPMAlgSHA256))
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

func TestVTPMInteropCheckpointRestore(t *testing.T) {
	ensureGlobalsInit(t)
	sockA := filepath.Join(boottest.ShortTempDir(t), "tpm-a.sock")
	sockB := filepath.Join(boottest.ShortTempDir(t), "tpm-b.sock")
	startRustServer(t, tpmInteropRunfile, sockA, "QUIT\n")
	startRustServer(t, tpmInteropRunfile, sockB, "QUIT\n")

	mem := newTestMemoryFile(t)
	defer mem.Destroy()
	creds := auth.NewRootCredentials(auth.NewRootUserNamespace())
	ctx := context.WithValues(context.Background(), map[any]any{
		auth.CtxCredentials:    creds,
		pgalloc.CtxMemoryFile:  mem,
		ktime.CtxRealtimeClock: &ktime.SyntheticClock{},
	})

	vfsObj := &vfs.VirtualFilesystem{}
	if err := vfsObj.Init(ctx); err != nil {
		t.Fatalf("vfs.Init: %v", err)
	}
	defer vfsObj.Release(ctx)
	vfsObj.MustRegisterFilesystemType(dev.Name, &dev.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	vfsObj.MustRegisterFilesystemType(tmpfs.Name, &tmpfs.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{AllowUserMount: true, AllowUserList: true})

	devA := vtpm.NewDevice(sockA)
	defer devA.Close()
	if err := devA.Register(vfsObj); err != nil {
		t.Fatalf("vtpm.Register: %v", err)
	}
	devMnt, err := vfsObj.MountDisconnected(ctx, creds, "", dev.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	})
	if err != nil {
		t.Fatalf("MountDisconnected(dev): %v", err)
	}
	defer devMnt.DecRef(ctx)
	devRoot := vfs.MakeVirtualDentry(devMnt, devMnt.Root())
	fdA, err := vfsObj.OpenAt(ctx, creds, &vfs.PathOperation{
		Root:  devRoot,
		Start: devRoot,
		Path:  fspath.Parse("/tpmrm0"),
	}, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open /tpmrm0: %v", err)
	}
	defer fdA.DecRef(ctx)

	// Start a real SHA-256 hash sequence on libtpms -> yields a transient handle (0x80xxxxxx).
	if _, err := fdA.Write(ctx, usermem.BytesIOSequence(buildHashSequenceStartCmd()), vfs.WriteOptions{}); err != nil {
		t.Fatalf("HashSequenceStart Write: %v", err)
	}
	hdr := make([]byte, 10)
	if n, err := fdA.Read(ctx, usermem.BytesIOSequence(hdr), vfs.ReadOptions{}); err != nil || n != 10 {
		t.Fatalf("partial Read(10): n=%d err=%v", n, err)
	}
	if rc := tpm2.TPMRC(binary.BigEndian.Uint32(hdr[6:10])); rc != tpm2.TPMRCSuccess {
		t.Fatalf("HashSequenceStart TPM_RC = %#x, want 0", rc)
	}

	// Capture real libtpms snapshot and save the open /tpmrm0 VFS FileDescription.
	if err := devA.PrepareCheckpoint(); err != nil {
		t.Fatalf("PrepareCheckpoint on real libtpms: %v", err)
	}
	var saved bytes.Buffer
	savedFDs := []*vfs.FileDescription{fdA}
	if _, err := state.Save(ctx, &saved, &savedFDs); err != nil {
		devA.ClearCheckpointSnapshot()
		t.Fatalf("state.Save(/tpmrm0): %v", err)
	}
	devA.ClearCheckpointSnapshot()

	// Leave-running continues serving the remaining 4-byte handle tail on Rust server A.
	tailA := make([]byte, 8)
	if n, err := fdA.Read(ctx, usermem.BytesIOSequence(tailA), vfs.ReadOptions{}); err != nil || n != 4 {
		t.Fatalf("leave-running tail Read: n=%d err=%v", n, err)
	}

	// Restore the VFS FileDescription into Rust server B and execute real TPM2_GetRandom(8).
	var restoredDev *vtpm.Device
	var restoredFDs []*vfs.FileDescription
	if _, err := state.Load(vtpm.WithRestore(ctx, sockB, &restoredDev), bytes.NewReader(saved.Bytes()), &restoredFDs); err != nil {
		t.Fatalf("state.Load into Rust server B: %v", err)
	}
	if restoredDev == nil || len(restoredFDs) != 1 || restoredFDs[0] == nil {
		t.Fatalf("restored vTPM state invalid: dev=%v fds=%v", restoredDev, restoredFDs)
	}
	restoredFD := restoredFDs[0]
	defer restoredDev.Close()
	defer restoredFD.DecRef(ctx)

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
}
