//go:build !rosetta_mobile_assets

package assets

import (
	"bytes"
	"encoding/binary"
	"io/fs"
	"testing"

	goerofs "github.com/erofs/go-erofs"
)

func TestPackagedEROFSLayoutAndModes(t *testing.T) {
	const (
		superblockOffset = 1024
		erofsMagicV1     = 0xe0f5e1e2
		blockSizeBits16K = 14
	)
	if len(packagedImage) < superblockOffset+16 {
		t.Fatalf("packagedImage too small: %d bytes", len(packagedImage))
	}
	if magic := binary.LittleEndian.Uint32(packagedImage[superblockOffset:]); magic != erofsMagicV1 {
		t.Fatalf("superblock magic=%#x, want %#x", magic, erofsMagicV1)
	}
	if bits := packagedImage[superblockOffset+12]; bits != blockSizeBits16K {
		t.Fatalf("blkszbits=%d, want %d (16 KiB)", bits, blockSizeBits16K)
	}

	img, err := goerofs.Open(bytes.NewReader(packagedImage))
	if err != nil {
		t.Fatalf("goerofs.Open: %v", err)
	}

	for _, check := range []struct {
		path string
		mode fs.FileMode
	}{
		{path: "opt", mode: fs.ModeDir | 0o555},
		{path: "run", mode: fs.ModeDir | 0o555},
		{path: "opt/init", mode: fs.ModeDir | 0o555},
		{path: "opt/glibc", mode: fs.ModeDir | 0o555},
		{path: "opt/xta64", mode: fs.ModeDir | 0o555},
		{path: "opt/init/tini", mode: 0o555},
		{path: "opt/glibc/SHA256SUMS", mode: 0o444},
		{path: "opt/glibc/lib/libc.so.6", mode: 0o555},
		{path: "opt/glibc/lib/ld-linux-aarch64.so.1", mode: 0o555},
		{path: "opt/xta64/boot", mode: 0o555},
		{path: "run/pulse", mode: fs.ModeDir | 0o555},
		{path: "run/display", mode: fs.ModeDir | 0o555},
		{path: "run/xdg", mode: fs.ModeDir | 0o555},
	} {
		info, err := fs.Lstat(img, check.path)
		if err != nil {
			t.Fatalf("Lstat(%q): %v", check.path, err)
		}
		got := info.Mode().Type() | info.Mode().Perm()
		if got != check.mode {
			t.Fatalf("%s mode=%v (%#o), want %v (%#o)", check.path, got, got, check.mode, check.mode)
		}
	}

	for _, dirPath := range []string{"run/pulse", "run/display", "run/xdg"} {
		entries, err := fs.ReadDir(img, dirPath)
		if err != nil {
			t.Fatalf("ReadDir(%q): %v", dirPath, err)
		}
		if len(entries) != 0 {
			t.Fatalf("%s entries=%d, want empty", dirPath, len(entries))
		}
	}

	if err := fs.WalkDir(img, ".", func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.Name() == ".metadata" {
			t.Fatalf("unexpected legacy .metadata file at %q", p)
		}
		return nil
	}); err != nil {
		t.Fatalf("WalkDir: %v", err)
	}
}
