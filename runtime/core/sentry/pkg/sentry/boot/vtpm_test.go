//go:build linux || android

package boot

import (
	"encoding/binary"
	"fmt"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/vtpm"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func TestVTPMDevicesSysfsUdevAndTransmit(t *testing.T) {
	sockPath := filepath.Join(t.TempDir(), "tpm")
	startSeqpacketMockServer(t, sockPath, func(fd int) {
		buf := make([]byte, 4096)
		oob := make([]byte, unix.CmsgSpace(4*4))
		for {
			n, rfds, err := recvSeqpacketMsg(fd, buf, oob)
			for _, rfd := range rfds {
				_ = unix.Close(rfd)
			}
			if err != nil || n < 16 {
				return
			}
			seq := binary.LittleEndian.Uint32(buf[4:8])
			// Reply with a minimal 14-byte TPM 2.0 response frame.
			var reply [16 + 14]byte
			binary.LittleEndian.PutUint32(reply[0:4], 0x3600) // TPM_RESP_OK
			binary.LittleEndian.PutUint32(reply[4:8], seq)
			binary.LittleEndian.PutUint32(reply[12:16], 14)
			binary.BigEndian.PutUint16(reply[16:18], 0x8001) // TPM_ST_NO_SESSIONS
			binary.BigEndian.PutUint32(reply[18:22], 14)
			binary.BigEndian.PutUint32(reply[22:26], 0) // TPM_RC_SUCCESS
			binary.BigEndian.PutUint32(reply[26:30], 0xDEADBEEF)
			_ = unix.Sendmsg(fd, reply[:], nil, nil, 0)
		}
	})

	r, ctx, root, _ := stageTestRuntime(
		t,
		"vtpm-probe",
		map[string]string{"dev.asl.tpm.socket": sockPath},
		[]specs.Mount{{Destination: "/dev", Type: "tmpfs"}},
		nil,
	)

	vfsObj := r.Kernel.VFS()

	// Verify /dev/tpm0 (10:224, 0660) and /dev/tpmrm0 (<dyn>:65536, 0666).
	st0, err := vfsObj.StatAt(ctx, r.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/tpm0")}, &vfs.StatOptions{})
	if err != nil || st0.Mode&linux.S_IFMT != linux.S_IFCHR || st0.RdevMajor != vtpm.RawMajor || st0.RdevMinor != vtpm.RawMinor || st0.Mode&0o777 != 0o660 {
		t.Fatalf("stat /dev/tpm0: st=%+v err=%v", st0, err)
	}
	stRM, err := vfsObj.StatAt(ctx, r.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/tpmrm0")}, &vfs.StatOptions{})
	if err != nil || stRM.Mode&linux.S_IFMT != linux.S_IFCHR || stRM.RdevMajor != r.vtpmDev.RMMajor() || stRM.RdevMinor != vtpm.RMMinor || stRM.Mode&0o777 != 0o666 {
		t.Fatalf("stat /dev/tpmrm0: st=%+v err=%v", stRM, err)
	}

	// Verify sysfs and udev database exist even when display/virtgpu is disabled.
	ver, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/class/tpm/tpm0/tpm_version_major")
	if err != nil || ver != "2\n" {
		t.Fatalf("/sys/class/tpm/tpm0/tpm_version_major = %q, err=%v", ver, err)
	}
	rmDevText, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/sys/class/tpmrm/tpmrm0/dev")
	wantRMDev := fmt.Sprintf("%d:%d\n", r.vtpmDev.RMMajor(), vtpm.RMMinor)
	if err != nil || rmDevText != wantRMDev {
		t.Fatalf("/sys/class/tpmrm/tpmrm0/dev = %q, want %q, err=%v", rmDevText, wantRMDev, err)
	}
	for _, udevPath := range []string{
		fmt.Sprintf("/run/udev/data/c%d:%d", vtpm.RawMajor, vtpm.RawMinor),
		fmt.Sprintf("/run/udev/data/c%d:%d", r.vtpmDev.RMMajor(), vtpm.RMMinor),
	} {
		if _, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, udevPath); err != nil {
			t.Fatalf("read %s: %v", udevPath, err)
		}
	}

	// Transmit a TPM 2.0 command through /dev/tpmrm0.
	fd, err := vfsObj.OpenAt(ctx, r.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/dev/tpmrm0")}, &vfs.OpenOptions{Flags: linux.O_RDWR})
	if err != nil {
		t.Fatalf("open /dev/tpmrm0: %v", err)
	}
	defer fd.DecRef(ctx)

	var cmd [12]byte
	binary.BigEndian.PutUint16(cmd[0:2], 0x8001)
	binary.BigEndian.PutUint32(cmd[2:6], 12)
	binary.BigEndian.PutUint32(cmd[6:10], 0x0000017B) // TPM_CC_GetRandom
	binary.BigEndian.PutUint16(cmd[10:12], 4)
	if n, err := fd.Write(ctx, usermem.BytesIOSequence(cmd[:]), vfs.WriteOptions{}); err != nil || n != int64(len(cmd)) {
		t.Fatalf("write /dev/tpmrm0: n=%d err=%v", n, err)
	}
	resp := make([]byte, 64)
	n, err := fd.Read(ctx, usermem.BytesIOSequence(resp), vfs.ReadOptions{})
	if err != nil || n != 14 {
		t.Fatalf("read /dev/tpmrm0: n=%d err=%v", n, err)
	}
	if got := binary.BigEndian.Uint32(resp[10:14]); got != 0xDEADBEEF {
		t.Fatalf("response payload = %#x, want 0xDEADBEEF", got)
	}
}
