package engine

import (
	"archive/tar"
	"bytes"
	"context"
	"errors"
	"io"
	gofs "io/fs"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/engine/go/internal/layer"
	"github.com/containerd/containerd/v2/core/mount"
	cacheutil "github.com/moby/buildkit/cache/util"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	fstypes "github.com/tonistiigi/fsutil/types"
	"golang.org/x/sys/unix"
)

func buildTestLayerTar(t testing.TB, entries []struct {
	hdr  tar.Header
	body string
}) []byte {
	t.Helper()
	var buf bytes.Buffer
	tw := tar.NewWriter(&buf)
	for _, e := range entries {
		hdr := e.hdr
		hdr.Format = tar.FormatPAX
		if hdr.Typeflag == tar.TypeReg {
			hdr.Size = int64(len(e.body))
		}
		if err := tw.WriteHeader(&hdr); err != nil {
			t.Fatalf("WriteHeader %s: %v", hdr.Name, err)
		}
		if e.body != "" {
			if _, err := tw.Write([]byte(e.body)); err != nil {
				t.Fatalf("Write %s: %v", hdr.Name, err)
			}
		}
	}
	if err := tw.Close(); err != nil {
		t.Fatalf("tw.Close: %v", err)
	}
	return buf.Bytes()
}

func TestBuildkitFSMountReader(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	mounts := makeLayeredTestMounts(t, host, dataDir)

	bk := &buildkitFS{host: host}
	ctx := context.Background()

	// MountReader ReadFile (full, ranged, maxSize exceeded).
	data, err := bk.ReadFile(ctx, mounts, cacheutil.ReadRequest{Filename: "/app/a.txt"}, 64)
	if err != nil || string(data) != "alpha-data" {
		t.Fatalf("ReadFile full = %q, err = %v", data, err)
	}
	ranged, err := bk.ReadFile(ctx, mounts, cacheutil.ReadRequest{
		Filename: "/app/a.txt",
		Range:    &cacheutil.FileRange{Offset: 2, Length: 3},
	}, 64)
	if err != nil || string(ranged) != "pha" {
		t.Fatalf("ReadFile range = %q, err = %v", ranged, err)
	}
	if _, err := bk.ReadFile(ctx, mounts, cacheutil.ReadRequest{Filename: "/app/a.txt"}, 4); err == nil {
		t.Fatalf("ReadFile expected maxSize error")
	}

	// MountReader ReadDir with IncludePattern.
	stats, err := bk.ReadDir(ctx, mounts, cacheutil.ReadDirRequest{Path: "/app", IncludePattern: "*.txt"})
	if err != nil {
		t.Fatalf("ReadDir: %v", err)
	}
	if len(stats) != 2 || stats[0].Path != "a.txt" || stats[1].Path != "b.txt" {
		t.Fatalf("ReadDir *.txt = %+v, want [a.txt b.txt]", stats)
	}

	// MountReader StatFile reports virtual UID/GID, mode, and symlink target.
	stB, err := bk.StatFile(ctx, mounts, "/app/b.txt")
	if err != nil {
		t.Fatalf("StatFile /app/b.txt: %v", err)
	}
	if stB.Uid != 30 || stB.Gid != 40 || os.FileMode(stB.Mode)&0o777 != 0o750 || stB.IsDir() {
		t.Fatalf("unexpected StatFile /app/b.txt: %+v", stB)
	}
	stDir, err := bk.StatFile(ctx, mounts, "/app")
	if err != nil || !stDir.IsDir() {
		t.Fatalf("StatFile /app IsDir=%v, err=%v", stDir != nil && stDir.IsDir(), err)
	}
	stLink, err := bk.StatFile(ctx, mounts, "/app/link")
	if err != nil || stLink.Linkname != "a.txt" {
		t.Fatalf("StatFile /app/link = %+v, err = %v", stLink, err)
	}
}

func TestDedupSpecMounts(t *testing.T) {
	in := []specs.Mount{
		{Destination: "/proc", Type: "proc"},
		{Destination: "/etc/hosts", Source: "/old/hosts"},
		{Destination: "/dev/shm", Type: "tmpfs"},
		{Destination: "/etc/hosts/", Source: "/new/hosts"},
	}
	got := dedupSpecMounts(in)
	if len(got) != 3 {
		t.Fatalf("dedupSpecMounts len = %d, want 3: %+v", len(got), got)
	}
	if got[0].Destination != "/proc" || got[1].Destination != "/dev/shm" || got[2].Source != "/new/hosts" {
		t.Fatalf("unexpected dedupSpecMounts result: %+v", got)
	}
}

func TestMaterializeReadOnlyOverlay(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	t.Cleanup(func() { _ = host.Close() })

	lower := filepath.Join(dataDir, "lower")
	t.Cleanup(func() { _ = host.RemoveAll(lower) })
	upper := filepath.Join(dataDir, "upper")
	for _, d := range []string{lower, upper} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("MkdirAll %s: %v", d, err)
		}
	}
	if err := layer.Apply(host, lower, bytes.NewReader(buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "sub/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "sub/lower.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "lower-val"},
	}))); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}
	if err := layer.Apply(host, upper, bytes.NewReader(buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "top.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "top-val"},
		{tar.Header{Name: "sub/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "sub/upper.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "upper-val"},
	}))); err != nil {
		t.Fatalf("Apply upper: %v", err)
	}

	exec := &buildkitExecutor{host: host}
	mt := mount.Mount{
		Type:    "overlay",
		Options: []string{"upperdir=" + upper, "lowerdir=" + lower},
	}

	fileStage := filepath.Join(dataDir, "stage-file")
	if err := os.MkdirAll(fileStage, 0o755); err != nil {
		t.Fatalf("MkdirAll: %v", err)
	}
	fileSrc, err := exec.materializeReadOnlyOverlay(context.Background(), mt, "/top.txt", fileStage)
	if err != nil {
		t.Fatalf("materializeReadOnlyOverlay file: %v", err)
	}
	raw, err := os.ReadFile(fileSrc)
	if err != nil || string(raw) != "top-val" {
		t.Fatalf("staged file %s = %q, err=%v", fileSrc, raw, err)
	}

	dirStage := filepath.Join(dataDir, "stage-dir")
	if err := os.MkdirAll(dirStage, 0o755); err != nil {
		t.Fatalf("MkdirAll: %v", err)
	}
	dirSrc, err := exec.materializeReadOnlyOverlay(context.Background(), mt, "/sub", dirStage)
	if err != nil {
		t.Fatalf("materializeReadOnlyOverlay dir: %v", err)
	}
	if dirSrc != dirStage {
		t.Fatalf("staged dir = %s, want %s", dirSrc, dirStage)
	}
	if b, err := os.ReadFile(filepath.Join(dirSrc, "lower.txt")); err != nil || string(b) != "lower-val" {
		t.Fatalf("staged lower.txt = %q, err=%v", b, err)
	}
	if b, err := os.ReadFile(filepath.Join(dirSrc, "upper.txt")); err != nil || string(b) != "upper-val" {
		t.Fatalf("staged upper.txt = %q, err=%v", b, err)
	}
}

func TestMaterializeReadOnlyOverlayCleanedByHostRemoveAll(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	t.Cleanup(func() { _ = host.Close() })

	lower := filepath.Join(dataDir, "lower")
	t.Cleanup(func() { _ = host.RemoveAll(lower) })
	if err := os.MkdirAll(lower, 0o755); err != nil {
		t.Fatalf("MkdirAll lower: %v", err)
	}
	if err := layer.Apply(host, lower, bytes.NewReader(buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "ro/", Typeflag: tar.TypeDir, Mode: 0o555}, ""},
		{tar.Header{Name: "ro/a.txt", Typeflag: tar.TypeReg, Mode: 0o444}, "readonly-data"},
		{tar.Header{Name: "ro/b.txt", Typeflag: tar.TypeLink, Linkname: "ro/a.txt"}, ""},
	}))); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}

	exec := &buildkitExecutor{host: host}
	stepDir := filepath.Join(dataDir, "step-ro")
	stageDir := filepath.Join(stepDir, "m0")
	if err := os.MkdirAll(stageDir, 0o755); err != nil {
		t.Fatalf("MkdirAll stageDir: %v", err)
	}
	mt := mount.Mount{
		Type:    "overlay",
		Options: []string{"lowerdir=" + lower},
	}
	if _, err := exec.materializeReadOnlyOverlay(context.Background(), mt, "/ro", stageDir); err != nil {
		t.Fatalf("materializeReadOnlyOverlay: %v", err)
	}
	if err := exec.host.RemoveAll(stepDir); err != nil {
		t.Fatalf("host.RemoveAll(%s): %v", stepDir, err)
	}
	if _, err := os.Stat(stepDir); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("stepDir still exists after host.RemoveAll: err=%v", err)
	}
}

func TestBuildkitFSScratchMountReader(t *testing.T) {
	bk := &buildkitFS{}
	ctx := context.Background()

	st, err := bk.StatFile(ctx, nil, "/")
	if err != nil {
		t.Fatalf("StatFile(/): %v", err)
	}
	if !os.FileMode(st.Mode).IsDir() {
		t.Fatalf("StatFile(/) mode = %v, want directory", os.FileMode(st.Mode))
	}

	entries, err := bk.ReadDir(ctx, nil, cacheutil.ReadDirRequest{Path: "/"})
	if err != nil {
		t.Fatalf("ReadDir(/): %v", err)
	}
	if len(entries) != 0 {
		t.Fatalf("ReadDir(/) len = %d, want 0", len(entries))
	}

	if _, err := bk.StatFile(ctx, nil, "/missing"); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("StatFile(/missing) = %v, want os.ErrNotExist", err)
	}
	if _, err := bk.ReadFile(ctx, nil, cacheutil.ReadRequest{Filename: "/missing"}, 64); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("ReadFile(/missing) = %v, want os.ErrNotExist", err)
	}
}

func TestBuildkitFSOpenFS(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	t.Cleanup(func() { _ = host.Close() })

	lower := filepath.Join(dataDir, "lower")
	upper := filepath.Join(dataDir, "upper")
	t.Cleanup(func() {
		_ = host.RemoveAll(lower)
		_ = host.RemoveAll(upper)
	})
	for _, d := range []string{lower, upper} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatal(err)
		}
	}
	if err := layer.Apply(host, lower, bytes.NewReader(buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "out/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "out/keep.txt", Typeflag: tar.TypeReg, Mode: 0o640, Uid: 1000, Gid: 1001}, "lower-keep"},
		{tar.Header{Name: "out/drop.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "gone"},
		{tar.Header{Name: "out/skipdir/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "out/skipdir/hidden.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "skip-me"},
		{tar.Header{Name: "out/skipfile/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "out/skipfile/1.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "one"},
		{tar.Header{Name: "out/skipfile/2.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "two"},
		{tar.Header{Name: "out/zsibling/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "out/zsibling/after.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "after"},
	}))); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}
	if err := layer.Apply(host, upper, bytes.NewReader(buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "out/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "out/.wh.drop.txt", Typeflag: tar.TypeReg, Mode: 0o000}, ""},
		{tar.Header{Name: "out/a.txt", Typeflag: tar.TypeReg, Mode: 0o600, Uid: 2000, Gid: 2001}, "shared-body"},
		{tar.Header{Name: "out/b.txt", Typeflag: tar.TypeLink, Linkname: "out/a.txt"}, ""},
		{tar.Header{Name: "out/sym", Typeflag: tar.TypeSymlink, Linkname: "a.txt"}, ""},
	}))); err != nil {
		t.Fatalf("Apply upper: %v", err)
	}

	mounts := []mount.Mount{{
		Type:    "overlay",
		Options: []string{"upperdir=" + upper, "lowerdir=" + lower},
	}}
	bk := &buildkitFS{host: host}

	fsys, release, err := bk.OpenFS(mounts, "/out")
	if err != nil {
		t.Fatalf("OpenFS(/out): %v", err)
	}
	defer func() {
		_ = release()
		_ = release() // idempotent release
	}()

	got := make(map[string]*fstypes.Stat)
	err = fsys.Walk(context.Background(), "", func(p string, d gofs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		info, err := d.Info()
		if err != nil {
			return err
		}
		st, ok := info.Sys().(*fstypes.Stat)
		if !ok {
			t.Fatalf("entry %s Sys() = %T, want *fstypes.Stat", p, info.Sys())
		}
		got[p] = st
		if p == "skipdir" || p == "skipfile/1.txt" {
			return gofs.SkipDir
		}
		return nil
	})
	if err != nil {
		t.Fatalf("Walk: %v", err)
	}

	if _, ok := got["drop.txt"]; ok {
		t.Fatalf("whiteout entry drop.txt leaked into OpenFS Walk")
	}
	if _, ok := got["skipdir/hidden.txt"]; ok {
		t.Fatalf("SkipDir did not skip skipdir children")
	}
	if _, ok := got["skipfile/2.txt"]; ok {
		t.Fatalf("SkipDir on non-directory did not skip remaining parent entries")
	}
	if _, ok := got["zsibling/after.txt"]; !ok {
		t.Fatalf("SkipDir on non-directory truncated subsequent sibling directories")
	}
	if st := got["keep.txt"]; st == nil || st.Uid != 1000 || st.Gid != 1001 || st.Size != int64(len("lower-keep")) {
		t.Fatalf("keep.txt stat = %+v", st)
	}
	if st := got["a.txt"]; st == nil || st.Uid != 2000 || st.Gid != 2001 || st.Linkname != "" || st.Size != int64(len("shared-body")) {
		t.Fatalf("a.txt stat = %+v", st)
	}
	if st := got["b.txt"]; st == nil || st.Linkname != "a.txt" || st.Size != 0 {
		t.Fatalf("b.txt hardlink stat = %+v, want Linkname=a.txt Size=0", st)
	}
	if st := got["sym"]; st == nil || st.Linkname != "a.txt" || os.FileMode(st.Mode)&os.ModeSymlink == 0 {
		t.Fatalf("sym stat = %+v", st)
	}

	rc, err := fsys.Open("keep.txt")
	if err != nil {
		t.Fatalf("Open(keep.txt): %v", err)
	}
	body, readErr := io.ReadAll(rc)
	_ = rc.Close()
	if readErr != nil || string(body) != "lower-keep" {
		t.Fatalf("Open(keep.txt) = (%q, %v)", body, readErr)
	}

	// Non-directory source is rejected with ENOTDIR.
	if _, _, err := bk.OpenFS(mounts, "/out/keep.txt"); err == nil {
		t.Fatalf("OpenFS on regular file expected error")
	}
}

func TestDecorfsChown(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	t.Cleanup(func() { _ = host.Close() })

	fp := filepath.Join(dataDir, "secret.txt")
	if err := os.WriteFile(fp, []byte("top-secret"), 0o400); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = host.RemoveAll(fp) })

	chown := decorfsChown(host)
	if err := chown(fp, 1000, 1001); err != nil {
		t.Fatalf("decorfsChown(1000, 1001): %v", err)
	}
	checkOwner := func(wantUID, wantGID uint32) {
		t.Helper()
		f, err := host.Resolve(fp, true)
		if err != nil {
			t.Fatalf("Resolve: %v", err)
		}
		defer f.Close()
		var st unix.Statx_t
		if err := f.Stat(f.FD(), &st); err != nil {
			t.Fatalf("Stat: %v", err)
		}
		if st.Uid != wantUID || st.Gid != wantGID {
			t.Fatalf("virtual owner = %d:%d, want %d:%d", st.Uid, st.Gid, wantUID, wantGID)
		}
	}
	checkOwner(1000, 1001)

	// POSIX -1 sentinel leaves the corresponding ID unchanged.
	if err := chown(fp, -1, 2002); err != nil {
		t.Fatalf("decorfsChown(-1, 2002): %v", err)
	}
	checkOwner(1000, 2002)

	// Resetting back to 0:0 clears virtual ownership cleanly.
	if err := chown(fp, 0, 0); err != nil {
		t.Fatalf("decorfsChown(0, 0): %v", err)
	}
	checkOwner(0, 0)
}
