package layer

import (
	"archive/tar"
	"bytes"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

func TestViewCopyDirPreservesAllMetadataAndSemantics(t *testing.T) {
	host, dataDir := openTestHost(t)
	dirs := makeLayerDirs(t, dataDir, "lower", "upper", "vol", "nonempty")
	lowerDir, upperDir, volDir, nonEmptyDir := dirs[0], dirs[1], dirs[2], dirs[3]

	ts := time.Date(2024, 3, 4, 5, 6, 7, 0, time.UTC)
	lowerTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "src/", Typeflag: tar.TypeDir, Mode: 0o755, ModTime: ts, AccessTime: ts}, ""},
		{tar.Header{Name: "src/deleted.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "gone"},
		{tar.Header{Name: "src/opaque/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "src/opaque/old.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "hidden"},
		{tar.Header{Name: "src/ro/", Typeflag: tar.TypeDir, Mode: 0o555, Uid: 33, Gid: 44, ModTime: ts, AccessTime: ts}, ""},
		{tar.Header{
			Name: "src/ro/orig.bin", Typeflag: tar.TypeReg, Mode: 0o4755, Uid: 100, Gid: 200,
			ModTime: ts, AccessTime: ts,
			PAXRecords: map[string]string{xattrRecord + "user.tag": "v1"},
		}, "shared-bytes"},
		{tar.Header{Name: "src/empty", Typeflag: tar.TypeReg, Mode: 0o600, Uid: 7, Gid: 8, ModTime: ts, AccessTime: ts}, ""},
		{tar.Header{Name: "src/pipe", Typeflag: tar.TypeFifo, Mode: 0o660, Uid: 11, Gid: 12, ModTime: ts, AccessTime: ts}, ""},
		{tar.Header{Name: "src/sym", Typeflag: tar.TypeSymlink, Linkname: "ro/orig.bin", Uid: 13, Gid: 14, ModTime: ts, AccessTime: ts}, ""},
		{tar.Header{Name: "src/sibling/", Typeflag: tar.TypeDir, Mode: 0o1777, ModTime: ts, AccessTime: ts}, ""},
		{tar.Header{Name: "src/sibling/hard.bin", Typeflag: tar.TypeLink, Linkname: "src/ro/orig.bin"}, ""},
	})
	if err := Apply(host, lowerDir, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}
	upperTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "src/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "src/.wh.deleted.txt", Typeflag: tar.TypeReg, Mode: 0}, ""},
		{tar.Header{Name: "src/opaque/", Typeflag: tar.TypeDir, Mode: 0o750, Uid: 55, Gid: 66, ModTime: ts, AccessTime: ts}, ""},
		{tar.Header{Name: "src/opaque/.wh..wh..opq", Typeflag: tar.TypeReg, Mode: 0}, ""},
		{tar.Header{Name: "src/opaque/new.txt", Typeflag: tar.TypeReg, Mode: 0o640, Uid: 77, Gid: 88}, "fresh"},
	})
	if err := Apply(host, upperDir, bytes.NewReader(upperTar)); err != nil {
		t.Fatalf("Apply upper: %v", err)
	}

	view, err := OpenView(host, []string{upperDir, lowerDir}, true, nil)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer view.Close()

	// Non-empty destination must remain untouched.
	if err := os.WriteFile(filepath.Join(nonEmptyDir, "keep"), []byte("existing"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := view.CopyDir("/src", nonEmptyDir); err != nil {
		t.Fatalf("CopyDir non-empty: %v", err)
	}
	if _, err := os.Stat(filepath.Join(nonEmptyDir, "empty")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("CopyDir modified non-empty destDir: %v", err)
	}

	// Error cases: missing source and non-directory source.
	if err := view.CopyDir("/does-not-exist", volDir); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("CopyDir missing = %v, want ErrNotExist", err)
	}
	if err := view.CopyDir("/src/empty", volDir); !errors.Is(err, unix.ENOTDIR) {
		t.Fatalf("CopyDir regular file = %v, want ENOTDIR", err)
	}

	// Full CopyDir into empty volume directory.
	if err := view.CopyDir("/src", volDir); err != nil {
		t.Fatalf("CopyDir /src: %v", err)
	}
	if fds, err := openFDsUnder(volDir); err != nil || fds != 0 {
		t.Fatalf("open FDs under volDir after CopyDir = %d, err=%v", fds, err)
	}

	dstView, err := OpenView(host, []string{volDir}, false, nil)
	if err != nil {
		t.Fatalf("OpenView volDir: %v", err)
	}
	defer dstView.Close()

	// Whiteouts & opaque-hidden entries must not appear; opaque xattr must not leak.
	for _, hidden := range []string{"/deleted.txt", "/.wh.deleted.txt", "/opaque/old.txt", "/opaque/.wh..wh..opq"} {
		if _, err := dstView.StatRaw(hidden, false); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("hidden entry %s leaked into CopyDir: %v", hidden, err)
		}
	}
	if rootFile, err := host.Resolve(filepath.Join(volDir, "opaque"), false); err != nil {
		t.Fatalf("Resolve opaque: %v", err)
	} else {
		defer rootFile.Close()
		if _, err := rootFile.GetXattr(OpaqueXattr, 0); !errors.Is(err, unix.ENODATA) {
			t.Fatalf("opaque xattr leaked into volume dir: err=%v", err)
		}
	}

	// Verify virtual owner, special mode bits, xattrs, timestamps, and cross-dir hardlink.
	orig, err := dstView.StatRaw("/ro/orig.bin", false)
	if err != nil {
		t.Fatalf("StatRaw /ro/orig.bin: %v", err)
	}
	if orig.Stat.Uid != 100 || orig.Stat.Gid != 200 || orig.Stat.Mode&0o7777 != 0o4755 {
		t.Fatalf("orig.bin metadata = uid=%d gid=%d mode=%#o", orig.Stat.Uid, orig.Stat.Gid, orig.Stat.Mode)
	}
	if string(orig.Xattrs["user.tag"]) != "v1" {
		t.Fatalf("orig.bin xattrs = %v, want user.tag=v1", orig.Xattrs)
	}
	if orig.Stat.Mtime.Sec != ts.Unix() {
		t.Fatalf("orig.bin mtime = %d, want %d", orig.Stat.Mtime.Sec, ts.Unix())
	}
	if body, err := dstView.ReadFile("/ro/orig.bin"); err != nil || string(body) != "shared-bytes" {
		t.Fatalf("orig.bin content = (%q, %v)", body, err)
	}

	hard, err := dstView.StatRaw("/sibling/hard.bin", false)
	if err != nil {
		t.Fatalf("StatRaw /sibling/hard.bin: %v", err)
	}
	if hard.Stat.Ino != orig.Stat.Ino || hard.Stat.Nlink != 2 {
		t.Fatalf("cross-dir hardlink broken: orig=(ino=%d nlink=%d) hard=(ino=%d nlink=%d)", orig.Stat.Ino, orig.Stat.Nlink, hard.Stat.Ino, hard.Stat.Nlink)
	}

	roDir, err := dstView.StatRaw("/ro", false)
	if err != nil {
		t.Fatalf("StatRaw /ro: %v", err)
	}
	if roDir.Stat.Uid != 33 || roDir.Stat.Gid != 44 || roDir.Stat.Mode&0o7777 != 0o555 || roDir.Stat.Mtime.Sec != ts.Unix() {
		t.Fatalf("/ro metadata damaged: uid=%d gid=%d mode=%#o mtime=%d", roDir.Stat.Uid, roDir.Stat.Gid, roDir.Stat.Mode, roDir.Stat.Mtime.Sec)
	}

	sibDir, err := dstView.StatRaw("/sibling", false)
	if err != nil || sibDir.Stat.Mode&0o7777 != 0o1777 {
		t.Fatalf("/sibling mode = %#o err=%v, want 01777", sibDir.Stat.Mode, err)
	}
	sym, err := dstView.StatRaw("/sym", false)
	if err != nil || !sym.IsSymlink() || sym.Linkname != "ro/orig.bin" || sym.Stat.Uid != 13 || sym.Stat.Gid != 14 {
		t.Fatalf("/sym = %+v err=%v", sym, err)
	}
	fifo, err := dstView.StatRaw("/pipe", false)
	if err != nil || uint32(fifo.Stat.Mode)&unix.S_IFMT != unix.S_IFIFO || fifo.Stat.Uid != 11 || fifo.Stat.Gid != 12 {
		t.Fatalf("/pipe = %+v err=%v", fifo, err)
	}
	empty, err := dstView.StatRaw("/empty", false)
	if err != nil || !empty.IsRegular() || empty.Stat.Size != 0 || empty.Stat.Uid != 7 || empty.Stat.Gid != 8 {
		t.Fatalf("/empty = %+v err=%v", empty, err)
	}
}

func TestViewReadDirEntriesAndResolveEdgeCases(t *testing.T) {
	host, dataDir := openTestHost(t)
	dirs := makeLayerDirs(t, dataDir, "l2", "l1", "l0", "mnt", "nested")
	l2, l1, l0, mntDir, nestedDir := dirs[0], dirs[1], dirs[2], dirs[3], dirs[4]

	if err := os.WriteFile(filepath.Join(mntDir, "m.txt"), []byte("mnt"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(nestedDir, "n.txt"), []byte("nested"), 0o644); err != nil {
		t.Fatal(err)
	}

	if err := Apply(host, l2, bytes.NewReader(buildTar(t, []tarEntry{
		{tar.Header{Name: "d/sub/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/base.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "base"},
		{tar.Header{Name: "d/sub/shadow_dir/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/shadow_dir/deep.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "deep"},
		{tar.Header{Name: "d/sub/shadow_file", Typeflag: tar.TypeReg, Mode: 0o644}, "file"},
		{tar.Header{Name: "d/sub/wh.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "wh"},
	}))); err != nil {
		t.Fatal(err)
	}
	if err := Apply(host, l1, bytes.NewReader(buildTar(t, []tarEntry{
		{tar.Header{Name: "d/sub/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/shadow_dir", Typeflag: tar.TypeReg, Mode: 0o644}, "now-file"},
		{tar.Header{Name: "d/sub/shadow_file/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/shadow_file/in.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "inside"},
		{tar.Header{Name: "d/sub/.wh.wh.txt", Typeflag: tar.TypeReg, Mode: 0}, ""},
	}))); err != nil {
		t.Fatal(err)
	}
	if err := Apply(host, l0, bytes.NewReader(buildTar(t, []tarEntry{
		{tar.Header{Name: "d/sub/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/rel", Typeflag: tar.TypeSymlink, Linkname: "base.txt"}, ""},
		{tar.Header{Name: "d/sub/loopA", Typeflag: tar.TypeSymlink, Linkname: "loopB"}, ""},
		{tar.Header{Name: "d/sub/loopB", Typeflag: tar.TypeSymlink, Linkname: "loopA"}, ""},
		{tar.Header{Name: "d/sub/abs", Typeflag: tar.TypeSymlink, Linkname: "/d/sub/mount/sub/n.txt"}, ""},
	}))); err != nil {
		t.Fatal(err)
	}

	v, err := OpenView(host, []string{l0, l1, l2}, true, []Mount{
		{Destination: "/d/sub/mount", Source: mntDir},
		{Destination: "/d/sub/mount/sub", Source: nestedDir},
	})
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer v.Close()

	entries, err := v.ReadDirEntries("/d/sub")
	if err != nil {
		t.Fatalf("ReadDirEntries /d/sub: %v", err)
	}
	gotNames := make([]string, len(entries))
	byName := make(map[string]*EntryInfo, len(entries))
	for i, e := range entries {
		gotNames[i] = e.Name
		byName[e.Name] = e
	}
	wantNames := []string{"abs", "base.txt", "loopA", "loopB", "mount", "rel", "shadow_dir", "shadow_file"}
	if !slices.Equal(gotNames, wantNames) {
		t.Fatalf("ReadDirEntries names = %v, want %v", gotNames, wantNames)
	}
	if !byName["shadow_dir"].IsRegular() {
		t.Fatalf("upper regular file did not shadow lower dir: %+v", byName["shadow_dir"])
	}
	if !byName["shadow_file"].IsDir() {
		t.Fatalf("upper dir did not shadow lower regular file: %+v", byName["shadow_file"])
	}
	if !byName["mount"].IsDir() {
		t.Fatalf("child mount entry not dir: %+v", byName["mount"])
	}

	// Relative symlink, absolute symlink crossing nested mounts, and error semantics.
	if got, err := v.ReadFile("/d/sub/rel"); err != nil || string(got) != "base" {
		t.Fatalf("ReadFile rel = (%q, %v)", got, err)
	}
	if got, err := v.ReadFile("/d/sub/abs"); err != nil || string(got) != "nested" {
		t.Fatalf("ReadFile abs nested mount = (%q, %v)", got, err)
	}
	if got, err := v.ReadFile("/d/sub/../../d/sub/mount/m.txt"); err != nil || string(got) != "mnt" {
		t.Fatalf("ReadFile .. across mount = (%q, %v)", got, err)
	}
	if _, err := v.StatRaw("/d/sub/base.txt/", true); !errors.Is(err, unix.ENOTDIR) {
		t.Fatalf("StatRaw file with trailing slash = %v, want ENOTDIR", err)
	}
	if _, err := v.StatRaw("/d/sub/base.txt/..", false); !errors.Is(err, unix.ENOTDIR) {
		t.Fatalf("StatRaw /file/.. = %v, want ENOTDIR", err)
	}
	if _, err := v.StatRaw("/d/sub/loopA", true); !errors.Is(err, unix.ELOOP) {
		t.Fatalf("StatRaw symlink loop = %v, want ELOOP", err)
	}
}

func setupDeepOverlayBench(b *testing.B, layersCount, fileCount int) (*decorfs.Host, *View, string) {
	b.Helper()
	dataDir := b.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		b.Fatalf("OpenHost: %v", err)
	}
	b.Cleanup(func() { _ = host.Close() })

	layerDirs := make([]string, layersCount)
	for i := range layersCount {
		dir := filepath.Join(dataDir, fmt.Sprintf("layer-%d", i))
		if err := os.MkdirAll(dir, 0o755); err != nil {
			b.Fatalf("MkdirAll: %v", err)
		}
		layerDirs[i] = dir
	}

	const deepDir = "a/b/c/d/e/f"
	baseEntries := []tarEntry{
		{tar.Header{Name: "a/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "a/b/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "a/b/c/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "a/b/c/d/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "a/b/c/d/e/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: deepDir + "/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
	}
	payload := string(bytes.Repeat([]byte("x"), 1024))
	for i := range fileCount {
		baseEntries = append(baseEntries, tarEntry{
			hdr:  tar.Header{Name: fmt.Sprintf("%s/file-%04d.txt", deepDir, i), Typeflag: tar.TypeReg, Mode: 0o644, Uid: 1000, Gid: 1000},
			body: payload,
		})
	}
	var buf bytes.Buffer
	tw := tar.NewWriter(&buf)
	now := time.Date(2025, 5, 6, 7, 8, 9, 0, time.UTC)
	for _, e := range baseEntries {
		hdr := e.hdr
		hdr.ModTime, hdr.AccessTime, hdr.Format = now, now, tar.FormatPAX
		if hdr.Typeflag == tar.TypeReg {
			hdr.Size = int64(len(e.body))
		}
		if err := tw.WriteHeader(&hdr); err != nil {
			b.Fatal(err)
		}
		if e.body != "" {
			if _, err := tw.Write([]byte(e.body)); err != nil {
				b.Fatal(err)
			}
		}
	}
	if err := tw.Close(); err != nil {
		b.Fatal(err)
	}
	if err := Apply(host, layerDirs[layersCount-1], bytes.NewReader(buf.Bytes())); err != nil {
		b.Fatalf("Apply base: %v", err)
	}
	for i := range layersCount - 1 {
		if err := os.MkdirAll(filepath.Join(layerDirs[i], deepDir), 0o755); err != nil {
			b.Fatal(err)
		}
	}
	v, err := OpenView(host, layerDirs, true, nil)
	if err != nil {
		b.Fatalf("OpenView: %v", err)
	}
	b.Cleanup(v.Close)
	return host, v, "/" + deepDir
}

func BenchmarkViewReadDirEntriesDeep(b *testing.B) {
	_, v, deepPath := setupDeepOverlayBench(b, 4, 200)
	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		entries, err := v.ReadDirEntries(deepPath)
		if err != nil || len(entries) != 200 {
			b.Fatalf("ReadDirEntries: len=%d err=%v", len(entries), err)
		}
	}
}

func BenchmarkViewStatRawDeep(b *testing.B) {
	_, v, deepPath := setupDeepOverlayBench(b, 4, 10)
	target := deepPath + "/file-0005.txt"
	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		if _, err := v.StatRaw(target, true); err != nil {
			b.Fatalf("StatRaw: %v", err)
		}
	}
}

func BenchmarkViewCopyDir(b *testing.B) {
	_, v, deepPath := setupDeepOverlayBench(b, 3, 100)
	b.ReportAllocs()
	b.ResetTimer()
	for range b.N {
		b.StopTimer()
		dst := b.TempDir()
		b.StartTimer()
		if err := v.CopyDir(deepPath, dst); err != nil {
			b.Fatalf("CopyDir: %v", err)
		}
	}
}
