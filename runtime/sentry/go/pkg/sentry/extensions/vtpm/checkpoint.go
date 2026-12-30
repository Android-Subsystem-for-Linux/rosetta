//go:build linux || android

package vtpm

import (
	goContext "context"
	"fmt"

	"gvisor.dev/gvisor/pkg/context"
)

const maxSnapshotBytes = 4 * 1024 * 1024

type restoreKey struct{}

type restoreSource struct {
	socketPath string
	restored   **Device
}

// WithRestore injects the target container's TpmService socket path into the
// Kernel.LoadFrom restore context and captures the restored Device pointer.
func WithRestore(ctx context.Context, socketPath string, restored **Device) context.Context {
	return context.WithValue(ctx, restoreKey{}, restoreSource{
		socketPath: socketPath,
		restored:   restored,
	})
}

// PrepareCheckpoint captures the live TPM 2.0 state (PERMANENT + VOLATILE +
// SAVE_STATE) sealed under AndroidKeyStore's global checkpoint key over D-Bus,
// holding it transiently on Device for Kernel.SaveTo. Non-destructive so
// --leave-running continues seamlessly.
func (d *Device) PrepareCheckpoint() error {
	d.mu.Lock()
	defer d.mu.Unlock()

	c, err := d.ensureClientLocked()
	if err != nil {
		return fmt.Errorf("vtpm: connect for checkpoint: %w", err)
	}
	blob, err := c.Snapshot(goContext.Background())
	if err != nil {
		return fmt.Errorf("vtpm: snapshot RPC: %w", err)
	}
	if len(blob) == 0 || len(blob) > maxSnapshotBytes {
		return fmt.Errorf("vtpm: invalid snapshot size (%d bytes)", len(blob))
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
		return fmt.Errorf("connect target TpmService: %w", err)
	}
	if err := c.Restore(goContext.Background(), sealed); err != nil {
		return fmt.Errorf("restore RPC: %w", err)
	}
	return nil
}
