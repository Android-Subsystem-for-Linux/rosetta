//go:build linux || android

package vtpm

import (
	goContext "context"
	"encoding/binary"
	"errors"
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
)

const maxSnapshotBytes = 4 * 1024 * 1024

type restoreKey struct{}

type restoreSource struct {
	socketPath string
	restored   **Device
}

// WithRestore injects the target container's TpmTrade socket path into the
// Kernel.LoadFrom restore context and captures the restored Device pointer.
func WithRestore(ctx context.Context, socketPath string, restored **Device) context.Context {
	return context.WithValue(ctx, restoreKey{}, restoreSource{
		socketPath: socketPath,
		restored:   restored,
	})
}

// PrepareCheckpoint captures the live TPM 2.0 state (PERMANENT + VOLATILE +
// SAVE_STATE) sealed under AndroidKeyStore's global checkpoint key via memfd,
// holding it transiently on Device for Kernel.SaveTo. Non-destructive so
// --leave-running continues seamlessly.
func (d *Device) PrepareCheckpoint() error {
	d.mu.Lock()
	defer d.mu.Unlock()

	c, err := d.ensureClientLocked()
	if err != nil {
		return fmt.Errorf("vtpm: connect for checkpoint: %w", err)
	}
	var pkt [tpmReqHdrSize]byte
	binary.LittleEndian.PutUint32(pkt[tpmReqOffOpcode:], tpmCmdSnapshot)

	reply, err := c.Call(pkt[:], tpmReqOffSeq)
	if err != nil {
		hostdev.CloseFDs(reply.FDs)
		return fmt.Errorf("vtpm: snapshot RPC: %w", err)
	}
	defer hostdev.CloseFDs(reply.FDs)

	if len(reply.Data) < tpmRespHdrSize {
		return fmt.Errorf("vtpm: short snapshot reply (%d bytes)", len(reply.Data))
	}
	opcode := binary.LittleEndian.Uint32(reply.Data[tpmRespOffOpcode:])
	status := int32(binary.LittleEndian.Uint32(reply.Data[tpmRespOffStatus:]))
	payloadLen := binary.LittleEndian.Uint32(reply.Data[tpmRespOffPayloadLen:])
	if opcode != tpmRespOK {
		return formatDeviceError("snapshot", status)
	}
	if len(reply.FDs) != 1 || payloadLen == 0 || int(payloadLen) > maxSnapshotBytes {
		return fmt.Errorf("vtpm: invalid snapshot reply (fds=%d len=%d)", len(reply.FDs), payloadLen)
	}
	blob, err := readExactFD(reply.FDs[0], int(payloadLen))
	if err != nil {
		return fmt.Errorf("vtpm: read snapshot memfd: %w", err)
	}
	d.savedSnapshot = blob
	return nil
}

// ClearCheckpointSnapshot drops the transient sealed snapshot after SaveTo so
// --leave-running retains no stale buffer in memory.
func (d *Device) ClearCheckpointSnapshot() {
	d.mu.Lock()
	d.savedSnapshot = nil
	d.mu.Unlock()
}

func (d *Device) afterLoad(ctx goContext.Context) {
	source, ok := ctx.Value(restoreKey{}).(restoreSource)
	if !ok || source.socketPath == "" {
		panic("vtpm: checkpoint image contains a TPM device; restore spec must enable dev.asl.tpm=true")
	}
	if len(d.savedSnapshot) == 0 {
		panic("vtpm: checkpoint image is missing sealed TPM snapshot state")
	}
	d.socketPath = source.socketPath
	if err := d.restoreSnapshot(d.savedSnapshot); err != nil {
		d.Close()
		panic(fmt.Sprintf("vtpm: restore TPM snapshot on %q: %v", source.socketPath, err))
	}
	d.savedSnapshot = nil
	if source.restored != nil {
		*source.restored = d
	}
}

func (d *Device) restoreSnapshot(sealed []byte) error {
	d.mu.Lock()
	defer d.mu.Unlock()

	c, err := d.ensureClientLocked()
	if err != nil {
		return fmt.Errorf("connect target TpmTrade: %w", err)
	}
	memfd, err := writeMemfd(sealed)
	if err != nil {
		return fmt.Errorf("create restore memfd: %w", err)
	}
	defer func() { _ = unix.Close(memfd) }()

	var pkt [tpmReqHdrSize]byte
	binary.LittleEndian.PutUint32(pkt[tpmReqOffOpcode:], tpmCmdRestore)
	binary.LittleEndian.PutUint32(pkt[tpmReqOffPayloadLen:], uint32(len(sealed)))

	reply, err := c.Call(pkt[:], tpmReqOffSeq, memfd)
	hostdev.CloseFDs(reply.FDs)
	if err != nil {
		return fmt.Errorf("restore RPC: %w", err)
	}
	if len(reply.Data) < tpmRespHdrSize {
		return fmt.Errorf("short restore reply (%d bytes)", len(reply.Data))
	}
	opcode := binary.LittleEndian.Uint32(reply.Data[tpmRespOffOpcode:])
	status := int32(binary.LittleEndian.Uint32(reply.Data[tpmRespOffStatus:]))
	if opcode != tpmRespOK {
		return formatDeviceError("restore", status)
	}
	return nil
}

func writeMemfd(data []byte) (int, error) {
	fd, err := unix.MemfdCreate("asl-tpm-restore", unix.MFD_CLOEXEC)
	if err != nil {
		return -1, err
	}
	written := 0
	for written < len(data) {
		n, err := unix.Write(fd, data[written:])
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			_ = unix.Close(fd)
			return -1, err
		}
		written += n
	}
	if _, err := unix.Seek(fd, 0, 0); err != nil {
		_ = unix.Close(fd)
		return -1, err
	}
	return fd, nil
}

func readExactFD(fd int, size int) ([]byte, error) {
	if _, err := unix.Seek(fd, 0, 0); err != nil {
		return nil, err
	}
	buf := make([]byte, size)
	read := 0
	for read < size {
		n, err := unix.Read(fd, buf[read:])
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return nil, err
		}
		if n == 0 {
			return nil, fmt.Errorf("unexpected EOF at %d/%d bytes", read, size)
		}
		read += n
	}
	return buf, nil
}
