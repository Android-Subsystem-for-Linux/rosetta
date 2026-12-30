//go:build linux || android

package dirent

import (
	"encoding/binary"
	"errors"
	"os"
	"path/filepath"
	"testing"

	"golang.org/x/sys/unix"
)

func TestForEachEnumeratesEntriesAndRewinds(t *testing.T) {
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "alpha"), []byte("a"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(root, "subdir"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("alpha", filepath.Join(root, "link")); err != nil {
		t.Fatal(err)
	}

	fd, err := unix.Open(root, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()

	// Exercise both caller-provided and default nil scratch buffers, verifying
	// that a second pass rewinds the directory descriptor.
	var scratch [4096]byte
	for _, buf := range [][]byte{scratch[:], nil} {
		seen := make(map[string]uint8)
		if err := ForEach(fd, buf, func(ino uint64, dType uint8, name []byte) {
			if ino == 0 {
				t.Errorf("entry %q reported zero inode", name)
			}
			seen[string(name)] = dType
		}); err != nil {
			t.Fatalf("ForEach(buf=%t): %v", buf != nil, err)
		}
		if len(seen) != 3 {
			t.Fatalf("got %d entries (%v), want 3", len(seen), seen)
		}
		for name, wantType := range map[string]uint8{
			"alpha":  unix.DT_REG,
			"subdir": unix.DT_DIR,
			"link":   unix.DT_LNK,
		} {
			got, ok := seen[name]
			if !ok {
				t.Fatalf("missing entry %q in %v", name, seen)
			}
			if got != wantType && got != unix.DT_UNKNOWN {
				t.Fatalf("entry %q dType = %d, want %d or DT_UNKNOWN", name, got, wantType)
			}
		}
	}
}

func TestParseBufferRejectsMalformedRecords(t *testing.T) {
	if err := parseBuffer(make([]byte, minDirent64RecLen-1), func(uint64, uint8, []byte) {}); !errors.Is(err, unix.EIO) {
		t.Fatalf("truncated record err = %v, want EIO", err)
	}

	badRecLen := make([]byte, 32)
	binary.LittleEndian.PutUint16(badRecLen[16:18], 8)
	if err := parseBuffer(badRecLen, func(uint64, uint8, []byte) {}); !errors.Is(err, unix.EIO) {
		t.Fatalf("short reclen err = %v, want EIO", err)
	}

	overflow := make([]byte, 24)
	binary.LittleEndian.PutUint16(overflow[16:18], 40)
	if err := parseBuffer(overflow, func(uint64, uint8, []byte) {}); !errors.Is(err, unix.EIO) {
		t.Fatalf("overflow reclen err = %v, want EIO", err)
	}
}
