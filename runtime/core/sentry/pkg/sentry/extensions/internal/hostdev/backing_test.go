//go:build linux || android

package hostdev

import (
	"testing"

	"golang.org/x/sys/unix"
)

func TestCreateMemfdBackingSealsSize(t *testing.T) {
	backing, err := CreateMemfdBacking("test-sealed", 5000)
	if err != nil {
		t.Fatalf("CreateMemfdBacking: %v", err)
	}
	defer func() {
		if err := backing.Close(); err != nil {
			t.Errorf("Close: %v", err)
		}
	}()

	fd := backing.FD()
	if fd < 0 {
		t.Fatalf("expected valid fd, got %d", fd)
	}

	const wantSeals = unix.F_SEAL_SHRINK | unix.F_SEAL_GROW | unix.F_SEAL_SEAL
	gotSeals, err := unix.FcntlInt(uintptr(fd), unix.F_GET_SEALS, 0)
	if err != nil {
		t.Fatalf("F_GET_SEALS: %v", err)
	}
	if gotSeals&wantSeals != wantSeals {
		t.Fatalf("seals = %#x, want at least %#x", gotSeals, wantSeals)
	}

	if err := unix.Ftruncate(fd, 0); err == nil {
		t.Fatalf("expected Ftruncate shrink to fail on sealed memfd")
	}
	if err := unix.Ftruncate(fd, int64(backing.size+4096)); err == nil {
		t.Fatalf("expected Ftruncate grow to fail on sealed memfd")
	}
}
