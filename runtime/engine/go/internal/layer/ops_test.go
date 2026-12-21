package layer

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

func openTestHost(t *testing.T) (*decorfs.Host, string) {
	t.Helper()
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	t.Cleanup(func() { _ = host.Close() })
	return host, dataDir
}

func makeLayerDirs(t *testing.T, base string, names ...string) []string {
	t.Helper()
	out := make([]string, len(names))
	for i, name := range names {
		dir := filepath.Join(base, name)
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatalf("MkdirAll %s: %v", dir, err)
		}
		out[i] = dir
	}
	return out
}

func TestViewFileOpsAndWhiteout(t *testing.T) {
	host, dataDir := openTestHost(t)
	dirs := makeLayerDirs(t, dataDir, "lower", "upper")
	lowerDir, upperDir := dirs[0], dirs[1]

	lowerTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "app/old.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "old"},
		{tar.Header{Name: "app/keep.txt", Typeflag: tar.TypeReg, Mode: 0o640, Uid: 100, Gid: 200}, "keep"},
		{tar.Header{Name: "dir/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "dir/stale.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "stale"},
	})
	if err := Apply(host, lowerDir, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}

	v, err := OpenView(host, []string{upperDir, lowerDir}, true, nil)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer v.Close()

	// Mkdir, Mkfile, Symlink with explicit owner and timestamp.
	ts := time.Date(2026, 1, 2, 3, 4, 5, 0, time.UTC)
	owner := &Owner{UID: 1000, GID: 2000}
	if err := v.Mkdir("/work/sub", 0o750, true, owner, &ts); err != nil {
		t.Fatalf("Mkdir: %v", err)
	}
	if err := v.Mkfile("/work/sub/hello.txt", []byte("world"), 0o640, owner, &ts); err != nil {
		t.Fatalf("Mkfile: %v", err)
	}
	if err := v.Symlink("hello.txt", "/work/sub/link.txt", owner, &ts); err != nil {
		t.Fatalf("Symlink: %v", err)
	}

	f, err := v.OpenFile("/work/sub/link.txt")
	if err != nil {
		t.Fatalf("OpenFile via symlink: %v", err)
	}
	got, err := io.ReadAll(f)
	_ = f.Close()
	if err != nil || string(got) != "world" {
		t.Fatalf("OpenFile content = %q, err = %v", got, err)
	}

	st, err := v.StatRaw("/work/sub/hello.txt", false)
	if err != nil {
		t.Fatalf("StatRaw file: %v", err)
	}
	if st.Stat.Uid != 1000 || st.Stat.Gid != 2000 || st.Stat.Mode&0o7777 != 0o640 {
		t.Fatalf("unexpected file metadata: uid=%d gid=%d mode=%#o", st.Stat.Uid, st.Stat.Gid, st.Stat.Mode)
	}
	linkSt, err := v.StatRaw("/work/sub/link.txt", false)
	if err != nil || !linkSt.IsSymlink() || linkSt.Linkname != "hello.txt" {
		t.Fatalf("StatRaw symlink = %+v, err = %v", linkSt, err)
	}

	// Rm lower-layer file creates an OCI whiteout and hides it from merged view.
	if err := v.Rm("/app/old.txt", false, false); err != nil {
		t.Fatalf("Rm lower file: %v", err)
	}
	if _, err := v.StatRaw("/app/old.txt", false); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("deleted lower file still visible: err = %v", err)
	}
	if _, err := os.Lstat(filepath.Join(upperDir, "app", ".wh.old.txt")); err != nil {
		t.Fatalf("expected whiteout marker in upper: %v", err)
	}

	// Rm missing fails unless allowNotFound is set.
	if err := v.Rm("/app/missing.txt", false, false); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("Rm missing = %v, want ErrNotExist", err)
	}
	if err := v.Rm("/app/missing.txt", true, false); err != nil {
		t.Fatalf("Rm missing allowNotFound: %v", err)
	}

	// Rm lower directory and recreate it: old lower children must stay hidden (opaque).
	if err := v.Rm("/dir", false, false); err != nil {
		t.Fatalf("Rm lower dir: %v", err)
	}
	if err := v.Mkdir("/dir", 0o755, false, nil, nil); err != nil {
		t.Fatalf("Mkdir recreated dir: %v", err)
	}
	entries, err := v.ReadDirEntries("/dir")
	if err != nil {
		t.Fatalf("ReadDirEntries /dir: %v", err)
	}
	if len(entries) != 0 {
		t.Fatalf("recreated dir leaked lower children: %d entries", len(entries))
	}

	// Wildcard expansion and removal.
	matches, err := v.ResolveWildcards("/app/*.txt", false)
	if err != nil {
		t.Fatalf("ResolveWildcards: %v", err)
	}
	if !slices.Equal(matches, []string{"/app/keep.txt"}) {
		t.Fatalf("ResolveWildcards = %v, want [/app/keep.txt]", matches)
	}
	if err := v.Rm("/app/*.txt", false, true); err != nil {
		t.Fatalf("Rm wildcard: %v", err)
	}
	if _, err := v.StatRaw("/app/keep.txt", false); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("wildcard-removed file still visible: err = %v", err)
	}
}

func TestViewCopyFromOverlay(t *testing.T) {
	host, dataDir := openTestHost(t)
	dirs := makeLayerDirs(t, dataDir, "src-lower", "src-upper", "dst-lower", "dst-upper")
	srcLower, srcUpper, dstLower, dstUpper := dirs[0], dirs[1], dirs[2], dirs[3]

	// Build an inner .tar.gz for ADD auto-unpack testing.
	innerTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "pkg/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "pkg/data.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "unpacked-payload"},
	})
	var gzBuf bytes.Buffer
	gzw := gzip.NewWriter(&gzBuf)
	if _, err := gzw.Write(innerTar); err != nil {
		t.Fatalf("gzip write: %v", err)
	}
	if err := gzw.Close(); err != nil {
		t.Fatalf("gzip close: %v", err)
	}

	srcLowerTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "src/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "src/run.sh", Typeflag: tar.TypeReg, Mode: 0o644}, "#!/bin/sh\necho hi\n"},
		{tar.Header{Name: "src/hard1.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "shared-inode"},
		{tar.Header{Name: "src/hard2.txt", Typeflag: tar.TypeLink, Linkname: "src/hard1.txt"}, ""},
		{tar.Header{Name: "src/skip.tmp", Typeflag: tar.TypeReg, Mode: 0o644}, "ignored"},
		{tar.Header{Name: "src/empty_other/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "src/sym", Typeflag: tar.TypeSymlink, Linkname: "run.sh"}, ""},
		{tar.Header{Name: "bundle.tar.gz", Typeflag: tar.TypeReg, Mode: 0o644}, gzBuf.String()},
	})
	if err := Apply(host, srcLower, bytes.NewReader(srcLowerTar)); err != nil {
		t.Fatalf("Apply srcLower: %v", err)
	}
	srcUpperTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "src/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "src/nested/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "src/nested/keep.go", Typeflag: tar.TypeReg, Mode: 0o644}, "package nested\n"},
	})
	if err := Apply(host, srcUpper, bytes.NewReader(srcUpperTar)); err != nil {
		t.Fatalf("Apply srcUpper: %v", err)
	}

	dstLowerTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "replace_me", Typeflag: tar.TypeReg, Mode: 0o644}, "was-a-file"},
	})
	if err := Apply(host, dstLower, bytes.NewReader(dstLowerTar)); err != nil {
		t.Fatalf("Apply dstLower: %v", err)
	}

	srcView, err := OpenView(host, []string{srcUpper, srcLower}, false, nil)
	if err != nil {
		t.Fatalf("OpenView src: %v", err)
	}
	defer srcView.Close()
	dstView, err := OpenView(host, []string{dstUpper, dstLower}, true, nil)
	if err != nil {
		t.Fatalf("OpenView dst: %v", err)
	}
	defer dstView.Close()

	ctx := context.Background()

	// 1. Copy directory with exclude, symbolic ModeStr (+x + setuid), and Owner.
	owner := &Owner{UID: 65534, GID: 65534}
	if err := dstView.CopyFrom(ctx, srcView, "/src", "/app", CopyOptions{
		Owner:           owner,
		ModeStr:         "a+x",
		DirCopyContents: true,
		CreateDestPath:  true,
		ExcludePatterns: []string{"*.tmp"},
	}); err != nil {
		t.Fatalf("CopyFrom /src -> /app: %v", err)
	}
	runInfo, err := dstView.StatRaw("/app/run.sh", false)
	if err != nil {
		t.Fatalf("StatRaw /app/run.sh: %v", err)
	}
	if runInfo.Stat.Uid != 65534 || runInfo.Stat.Gid != 65534 || runInfo.Stat.Mode&0o7777 != 0o755 {
		t.Fatalf("unexpected /app/run.sh metadata: uid=%d gid=%d mode=%#o", runInfo.Stat.Uid, runInfo.Stat.Gid, runInfo.Stat.Mode)
	}
	if _, err := dstView.StatRaw("/app/skip.tmp", false); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("excluded file was copied: err = %v", err)
	}
	h1, err := dstView.StatRaw("/app/hard1.txt", false)
	if err != nil {
		t.Fatalf("StatRaw hard1: %v", err)
	}
	h2, err := dstView.StatRaw("/app/hard2.txt", false)
	if err != nil {
		t.Fatalf("StatRaw hard2: %v", err)
	}
	if h1.Stat.Ino != h2.Stat.Ino || h1.Stat.Nlink != 2 {
		t.Fatalf("hardlink broken: ino %d vs %d, nlink=%d", h1.Stat.Ino, h2.Stat.Ino, h1.Stat.Nlink)
	}
	sym, err := dstView.StatRaw("/app/sym", false)
	if err != nil || !sym.IsSymlink() || sym.Linkname != "run.sh" {
		t.Fatalf("symlink broken: %+v, err=%v", sym, err)
	}

	// 2. IncludePatterns must NOT create unrelated empty directories.
	if err := dstView.CopyFrom(ctx, srcView, "/src", "/only-go", CopyOptions{
		DirCopyContents: true,
		CreateDestPath:  true,
		IncludePatterns: []string{"**/*.go"},
	}); err != nil {
		t.Fatalf("CopyFrom include *.go: %v", err)
	}
	if _, err := dstView.StatRaw("/only-go/nested/keep.go", false); err != nil {
		t.Fatalf("expected included go file: %v", err)
	}
	if _, err := dstView.StatRaw("/only-go/empty_other", false); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("unrelated empty dir should not be copied under IncludePatterns: err=%v", err)
	}

	// 3. Numeric setuid mode (0o4755) + FollowSymlink (explicit dest and dest dir).
	setuidMode := uint16(0o4755)
	if err := dstView.CopyFrom(ctx, srcView, "/src/sym", "/bin/suid-tool", CopyOptions{
		Mode:           &setuidMode,
		FollowSymlink:  true,
		CreateDestPath: true,
	}); err != nil {
		t.Fatalf("CopyFrom setuid: %v", err)
	}
	suid, err := dstView.StatRaw("/bin/suid-tool", false)
	if err != nil {
		t.Fatalf("StatRaw suid-tool: %v", err)
	}
	if !suid.IsRegular() || suid.Stat.Mode&0o7777 != 0o4755 {
		t.Fatalf("unexpected suid-tool: type=%#o mode=%#o", uint32(suid.Stat.Mode)&unix.S_IFMT, suid.Stat.Mode&0o7777)
	}
	if err := dstView.CopyFrom(ctx, srcView, "/src/sym", "/followed/", CopyOptions{
		FollowSymlink:  true,
		CreateDestPath: true,
	}); err != nil {
		t.Fatalf("CopyFrom followed symlink into dir: %v", err)
	}
	if followed, err := dstView.StatRaw("/followed/sym", false); err != nil || !followed.IsRegular() {
		t.Fatalf("expected /followed/sym regular file, got %+v err=%v", followed, err)
	}

	// 4. ADD archive auto-unpack with chown.
	if err := dstView.CopyFrom(ctx, srcView, "/bundle.tar.gz", "/unpacked/", CopyOptions{
		Owner:                            &Owner{UID: 500, GID: 501},
		CreateDestPath:                   true,
		AttemptUnpackDockerCompatibility: true,
	}); err != nil {
		t.Fatalf("CopyFrom unpack: %v", err)
	}
	raw, err := dstView.ReadFile("/unpacked/pkg/data.txt")
	if err != nil || string(raw) != "unpacked-payload" {
		t.Fatalf("unpacked content = %q, err = %v", raw, err)
	}
	unpackedStat, err := dstView.StatRaw("/unpacked/pkg/data.txt", false)
	if err != nil || unpackedStat.Stat.Uid != 500 || unpackedStat.Stat.Gid != 501 {
		t.Fatalf("unpacked owner = %+v, err = %v", unpackedStat, err)
	}

	// 5. Copying a directory over an existing lower-layer regular file replaces it cleanly.
	if err := dstView.CopyFrom(ctx, srcView, "/src/nested", "/replace_me", CopyOptions{
		DirCopyContents:                true,
		CreateDestPath:                 true,
		AlwaysReplaceExistingDestPaths: true,
	}); err != nil {
		t.Fatalf("CopyFrom dir over lower file: %v", err)
	}
	replaced, err := dstView.StatRaw("/replace_me", false)
	if err != nil || !replaced.IsDir() {
		t.Fatalf("expected /replace_me to become a dir: %+v, err=%v", replaced, err)
	}
}

func TestViewMkfileRejectsExistingDirectory(t *testing.T) {
	host, dataDir := openTestHost(t)
	dirs := makeLayerDirs(t, dataDir, "lower", "upper")
	lowerDir, upperDir := dirs[0], dirs[1]

	lowerTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "lowerdir/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "lowerdir/keep.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "lower-keep"},
		{tar.Header{Name: "regular.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "v1"},
	})
	if err := Apply(host, lowerDir, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}

	v, err := OpenView(host, []string{upperDir, lowerDir}, true, nil)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer v.Close()

	if err := v.Mkdir("/upperdir", 0o755, false, nil, nil); err != nil {
		t.Fatalf("Mkdir /upperdir: %v", err)
	}
	if err := v.Mkfile("/upperdir/keep.txt", []byte("upper-keep"), 0o644, nil, nil); err != nil {
		t.Fatalf("Mkfile /upperdir/keep.txt: %v", err)
	}

	// Mkfile must fail with EISDIR on both upper and lower directories without removing them.
	if err := v.Mkfile("/upperdir", []byte("bad"), 0o644, nil, nil); !errors.Is(err, unix.EISDIR) {
		t.Fatalf("Mkfile /upperdir = %v, want EISDIR", err)
	}
	if got, err := v.ReadFile("/upperdir/keep.txt"); err != nil || string(got) != "upper-keep" {
		t.Fatalf("upperdir contents corrupted: %q, err=%v", got, err)
	}

	if err := v.Mkfile("/lowerdir", []byte("bad"), 0o644, nil, nil); !errors.Is(err, unix.EISDIR) {
		t.Fatalf("Mkfile /lowerdir = %v, want EISDIR", err)
	}
	if got, err := v.ReadFile("/lowerdir/keep.txt"); err != nil || string(got) != "lower-keep" {
		t.Fatalf("lowerdir contents corrupted: %q, err=%v", got, err)
	}

	// Overwriting an existing regular file still works.
	if err := v.Mkfile("/regular.txt", []byte("v2"), 0o644, nil, nil); err != nil {
		t.Fatalf("Mkfile overwrite regular file: %v", err)
	}
	if got, err := v.ReadFile("/regular.txt"); err != nil || string(got) != "v2" {
		t.Fatalf("ReadFile /regular.txt = %q, err=%v", got, err)
	}
}
