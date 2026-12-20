package layer

import (
	"archive/tar"
	"bytes"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

func TestApplyExportRoundTrip(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	srcDir := filepath.Join(dataDir, "layer-src")
	dstDir := filepath.Join(dataDir, "layer-dst")
	for _, d := range []string{srcDir, dstDir} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("MkdirAll %s: %v", d, err)
		}
	}

	input := buildTar(t, []tarEntry{
		{tar.Header{Name: "dir/", Typeflag: tar.TypeDir, Mode: 0o750, Uid: 1000, Gid: 2000}, ""},
		{tar.Header{Name: "dir/.wh..wh..opq", Typeflag: tar.TypeReg, Mode: 0}, ""},
		{tar.Header{Name: "dir/.wh.deleted", Typeflag: tar.TypeReg, Mode: 0}, ""},
		{tar.Header{
			Name: "dir/file.txt", Typeflag: tar.TypeReg, Mode: 0o400, Uid: 123, Gid: 456,
			PAXRecords: map[string]string{xattrRecord + "user.tag": "hello"},
		}, "payload"},
		{tar.Header{Name: "dir/hard.txt", Typeflag: tar.TypeLink, Linkname: "dir/file.txt"}, ""},
		{tar.Header{Name: "dir/sym", Typeflag: tar.TypeSymlink, Linkname: "file.txt", Uid: 10, Gid: 20}, ""},
	})

	if err := Apply(host, srcDir, bytes.NewReader(input)); err != nil {
		t.Fatalf("Apply src: %v", err)
	}

	var exported bytes.Buffer
	if err := Export(host, srcDir, &exported, nil); err != nil {
		t.Fatalf("Export: %v", err)
	}

	// Verify exported tar entries directly.
	seen, bodies := readTarMap(t, exported.Bytes())

	if _, ok := seen["dir/.wh..wh..opq"]; !ok {
		t.Fatalf("missing opaque marker in export: %v", seen)
	}
	if _, ok := seen["dir/.wh.deleted"]; !ok {
		t.Fatalf("missing whiteout in export: %v", seen)
	}
	fileHdr := seen["dir/file.txt"]
	if fileHdr == nil || fileHdr.Uid != 123 || fileHdr.Gid != 456 || fileHdr.Mode&0o7777 != 0o400 {
		t.Fatalf("unexpected file header: %+v", fileHdr)
	}
	if got := fileHdr.PAXRecords[xattrRecord+"user.tag"]; got != "hello" {
		t.Fatalf("xattr user.tag = %q, want hello", got)
	}
	if bodies["dir/file.txt"] != "payload" {
		t.Fatalf("file body = %q, want payload", bodies["dir/file.txt"])
	}
	hardHdr := seen["dir/hard.txt"]
	if hardHdr == nil || hardHdr.Typeflag != tar.TypeLink || hardHdr.Linkname != "dir/file.txt" {
		t.Fatalf("unexpected hardlink header: %+v", hardHdr)
	}
	symHdr := seen["dir/sym"]
	if symHdr == nil || symHdr.Typeflag != tar.TypeSymlink || symHdr.Linkname != "file.txt" || symHdr.Uid != 10 || symHdr.Gid != 20 {
		t.Fatalf("unexpected symlink header: %+v", symHdr)
	}
	if dirHdr := seen["dir/"]; dirHdr == nil || dirHdr.PAXRecords[xattrRecord+OpaqueXattr] != "" {
		t.Fatalf("opaque xattr leaked into dir header: %+v", dirHdr)
	}

	// Re-apply exported tar into a fresh directory and verify decorfs state.
	if err := Apply(host, dstDir, bytes.NewReader(exported.Bytes())); err != nil {
		t.Fatalf("Apply dst: %v", err)
	}
	root, err := host.Resolve(dstDir, false)
	if err != nil {
		t.Fatalf("Resolve dst: %v", err)
	}
	defer root.Close()
	dir, err := root.Lookup("dir")
	if err != nil {
		t.Fatalf("Lookup dir: %v", err)
	}
	defer dir.Close()
	if val, err := dir.GetXattr(OpaqueXattr, 0); err != nil || val != "y" {
		t.Fatalf("restored dir opaque = (%q, %v), want (y, nil)", val, err)
	}
	f1, err := dir.Lookup("file.txt")
	if err != nil {
		t.Fatalf("Lookup file.txt: %v", err)
	}
	defer f1.Close()
	f2, err := dir.Lookup("hard.txt")
	if err != nil {
		t.Fatalf("Lookup hard.txt: %v", err)
	}
	defer f2.Close()
	var st1, st2 unix.Statx_t
	if err := f1.Stat(f1.FD(), &st1); err != nil {
		t.Fatalf("Stat f1: %v", err)
	}
	if err := f2.Stat(f2.FD(), &st2); err != nil {
		t.Fatalf("Stat f2: %v", err)
	}
	if st1.Ino != st2.Ino || st1.Nlink != 2 {
		t.Fatalf("hardlink lost after round-trip: f1=(ino=%d nlink=%d) f2=(ino=%d nlink=%d)", st1.Ino, st1.Nlink, st2.Ino, st2.Nlink)
	}
}
