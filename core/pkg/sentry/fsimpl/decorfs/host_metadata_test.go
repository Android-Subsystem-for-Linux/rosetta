//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"testing"

	"gvisor.dev/gvisor/pkg/abi/linux"
)

func TestPrivilegeClearingPreservesCurrentPermissionBits(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	file := f.lookup("file")
	if err := file.Chmod(0o6754); err != nil {
		t.Fatal(err)
	}
	// Mode is not requested, so its stale value must not replace current bits.
	change := linux.Statx{Mask: linux.STATX_UID, UID: 42, Mode: 0o600}
	if failed, err := file.SetStat(&change, true); failed != 0 || err != nil {
		t.Fatalf("setstat failed=%#x: %v", failed, err)
	}
	if got := f.stat(file); got.Mode&0o7777 != 0o754 || got.Uid != 42 {
		t.Fatalf("privilege clearing changed ordinary permissions: mode=%#o uid=%d", got.Mode, got.Uid)
	}
}
