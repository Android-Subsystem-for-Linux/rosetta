package engine

import (
	"archive/tar"
	"bytes"
	"context"
	"errors"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/engine/go/internal/layer"
	"github.com/containerd/containerd/v2/core/mount"
	cacheutil "github.com/moby/buildkit/cache/util"
	specs "github.com/opencontainers/runtime-spec/specs-go"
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

	lowerDir := filepath.Join(dataDir, "lower")
	upperDir := filepath.Join(dataDir, "upper")
	for _, d := range []string{lowerDir, upperDir} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("MkdirAll %s: %v", d, err)
		}
	}

	lowerTar := buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "app/a.txt", Typeflag: tar.TypeReg, Mode: 0o644, Uid: 10, Gid: 20}, "alpha-data"},
		{tar.Header{Name: "app/ignored.log", Typeflag: tar.TypeReg, Mode: 0o644}, "log-v1"},
		{tar.Header{Name: "app/link", Typeflag: tar.TypeSymlink, Linkname: "a.txt"}, ""},
	})
	if err := layer.Apply(host, lowerDir, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}
	upperTar := buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "app/b.txt", Typeflag: tar.TypeReg, Mode: 0o750, Uid: 30, Gid: 40}, "beta-data"},
	})
	if err := layer.Apply(host, upperDir, bytes.NewReader(upperTar)); err != nil {
		t.Fatalf("Apply upper: %v", err)
	}

	mounts := []mount.Mount{{
		Type:    "overlay",
		Source:  "overlay",
		Options: []string{"lowerdir=" + lowerDir, "upperdir=" + upperDir},
	}}
	mountFn := func() ([]mount.Mount, func() error, error) {
		return mounts, func() error { return nil }, nil
	}

	bk := &buildkitFS{host: host}
	sess := bk.NewSession()
	defer func() { _ = sess.Close() }()
	ctx := context.Background()

	// MountSession ReadFile (full, ranged, maxSize exceeded).
	data, err := sess.ReadFile(ctx, "ref-1", mountFn, cacheutil.ReadRequest{Filename: "/app/a.txt"}, 64)
	if err != nil || string(data) != "alpha-data" {
		t.Fatalf("ReadFile full = %q, err = %v", data, err)
	}
	ranged, err := sess.ReadFile(ctx, "ref-1", mountFn, cacheutil.ReadRequest{
		Filename: "/app/a.txt",
		Range:    &cacheutil.FileRange{Offset: 2, Length: 3},
	}, 64)
	if err != nil || string(ranged) != "pha" {
		t.Fatalf("ReadFile range = %q, err = %v", ranged, err)
	}
	if _, err := sess.ReadFile(ctx, "ref-1", mountFn, cacheutil.ReadRequest{Filename: "/app/a.txt"}, 4); err == nil {
		t.Fatalf("ReadFile expected maxSize error")
	}

	// MountSession ReadDir with IncludePattern.
	stats, err := sess.ReadDir(ctx, "ref-1", mountFn, cacheutil.ReadDirRequest{Path: "/app", IncludePattern: "*.txt"})
	if err != nil {
		t.Fatalf("ReadDir: %v", err)
	}
	if len(stats) != 2 || stats[0].Path != "a.txt" || stats[1].Path != "b.txt" {
		t.Fatalf("ReadDir *.txt = %+v, want [a.txt b.txt]", stats)
	}

	// MountSession StatFile reports virtual UID/GID, mode, and symlink target.
	stB, err := sess.StatFile(ctx, "ref-1", mountFn, "/app/b.txt")
	if err != nil {
		t.Fatalf("StatFile /app/b.txt: %v", err)
	}
	if stB.Uid != 30 || stB.Gid != 40 || os.FileMode(stB.Mode)&0o777 != 0o750 || stB.IsDir() {
		t.Fatalf("unexpected StatFile /app/b.txt: %+v", stB)
	}
	stDir, err := sess.StatFile(ctx, "ref-1", mountFn, "/app")
	if err != nil || !stDir.IsDir() {
		t.Fatalf("StatFile /app IsDir=%v, err=%v", stDir != nil && stDir.IsDir(), err)
	}
	stLink, err := sess.StatFile(ctx, "ref-1", mountFn, "/app/link")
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
	sess := bk.NewSession()
	defer func() { _ = sess.Close() }()
	ctx := context.Background()
	scratchFn := func() ([]mount.Mount, func() error, error) {
		return nil, func() error { return nil }, nil
	}

	st, err := sess.StatFile(ctx, "scratch", scratchFn, "/")
	if err != nil {
		t.Fatalf("StatFile(/): %v", err)
	}
	if !os.FileMode(st.Mode).IsDir() {
		t.Fatalf("StatFile(/) mode = %v, want directory", os.FileMode(st.Mode))
	}

	entries, err := sess.ReadDir(ctx, "scratch", scratchFn, cacheutil.ReadDirRequest{Path: "/"})
	if err != nil {
		t.Fatalf("ReadDir(/): %v", err)
	}
	if len(entries) != 0 {
		t.Fatalf("ReadDir(/) len = %d, want 0", len(entries))
	}

	if _, err := sess.StatFile(ctx, "scratch", scratchFn, "/missing"); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("StatFile(/missing) = %v, want os.ErrNotExist", err)
	}
	if _, err := sess.ReadFile(ctx, "scratch", scratchFn, cacheutil.ReadRequest{Filename: "/missing"}, 64); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("ReadFile(/missing) = %v, want os.ErrNotExist", err)
	}
}
