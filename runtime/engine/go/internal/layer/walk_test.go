package layer

import (
	"archive/tar"
	"bytes"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

type walkedItem struct {
	path string
	kind string
	link string
}

func classifyMode(m os.FileMode) string {
	switch {
	case m.IsDir():
		return "dir"
	case m&os.ModeSymlink != 0:
		return "symlink"
	default:
		return "file"
	}
}

func TestViewWalkTree(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	t.Cleanup(func() { _ = host.Close() })

	lower := filepath.Join(dataDir, "lower")
	upper := filepath.Join(dataDir, "upper")
	for _, d := range []string{lower, upper} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("MkdirAll %s: %v", d, err)
		}
	}

	lowerTar := buildTar(t, []tarEntry{
		{hdr: tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "app/keep.txt", Typeflag: tar.TypeReg, Mode: 0o000, Uid: 1000, Gid: 1000}, body: "secret"},
		{hdr: tar.Header{Name: "app/hardlink.txt", Typeflag: tar.TypeLink, Linkname: "app/keep.txt"}},
		{hdr: tar.Header{Name: "app/gone.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "deleted"},
		{hdr: tar.Header{Name: "app/link", Typeflag: tar.TypeSymlink, Linkname: "keep.txt"}},
		{hdr: tar.Header{Name: "opq/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "opq/old.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "hidden"},
		{hdr: tar.Header{Name: "shadow_dir/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "shadow_dir/child.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "under-dir"},
		{hdr: tar.Header{Name: "shadow_file", Typeflag: tar.TypeReg, Mode: 0o644}, body: "was-file"},
	})
	if err := Apply(host, lower, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}

	upperTar := buildTar(t, []tarEntry{
		{hdr: tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "app/.wh.gone.txt", Typeflag: tar.TypeReg, Mode: 0o000}},
		{hdr: tar.Header{Name: "app/new.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "fresh"},
		{hdr: tar.Header{Name: "opq/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "opq/.wh..wh..opq", Typeflag: tar.TypeReg, Mode: 0o000}},
		{hdr: tar.Header{Name: "opq/fresh.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "visible"},
		{hdr: tar.Header{Name: "shadow_dir", Typeflag: tar.TypeReg, Mode: 0o644}, body: "now-file"},
		{hdr: tar.Header{Name: "shadow_file/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "shadow_file/inner.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "now-dir"},
	})
	if err := Apply(host, upper, bytes.NewReader(upperTar)); err != nil {
		t.Fatalf("Apply upper: %v", err)
	}

	v, err := OpenView(host, []string{upper, lower}, false, nil)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer v.Close()

	var got []walkedItem
	if err := v.WalkTree("/", func(rel string, mode os.FileMode, linkname string) error {
		got = append(got, walkedItem{path: rel, kind: classifyMode(mode), link: linkname})
		return nil
	}); err != nil {
		t.Fatalf("WalkTree(/): %v", err)
	}

	want := []walkedItem{
		{path: "/", kind: "dir"},
		{path: "/app", kind: "dir"},
		{path: "/app/hardlink.txt", kind: "file"},
		{path: "/app/keep.txt", kind: "file"},
		{path: "/app/link", kind: "symlink", link: "keep.txt"},
		{path: "/app/new.txt", kind: "file"},
		{path: "/opq", kind: "dir"},
		{path: "/opq/fresh.txt", kind: "file"},
		{path: "/shadow_dir", kind: "file"},
		{path: "/shadow_file", kind: "dir"},
		{path: "/shadow_file/inner.txt", kind: "file"},
	}
	if !slices.Equal(got, want) {
		t.Fatalf("WalkTree(/) =\n%+v\nwant:\n%+v", got, want)
	}

	// Missing scan root returns nil with zero callbacks.
	called := 0
	if err := v.WalkTree("/does-not-exist", func(string, os.FileMode, string) error {
		called++
		return nil
	}); err != nil || called != 0 {
		t.Fatalf("WalkTree(/does-not-exist) = %v (called=%d), want nil, 0", err, called)
	}

	// Non-directory ancestor returns ENOTDIR.
	if err := v.WalkTree("/app/new.txt/child", func(string, os.FileMode, string) error {
		return nil
	}); !errors.Is(err, unix.ENOTDIR) {
		t.Fatalf("WalkTree(/app/new.txt/child) = %v, want ENOTDIR", err)
	}

	// No-follow helpers preserve symlink, virtual UID/GID, and 0000 DAC widening.
	if mode, err := v.LstatMode("/app/link"); err != nil || mode&os.ModeSymlink == 0 {
		t.Fatalf("LstatMode(/app/link) = %v, %v; want symlink", mode, err)
	}
	if target, err := v.ReadlinkNoFollow("/app/link"); err != nil || target != "keep.txt" {
		t.Fatalf("ReadlinkNoFollow(/app/link) = %q, %v; want keep.txt", target, err)
	}
	if info, err := v.StatNoFollow("/app/keep.txt"); err != nil || info.Stat.Uid != 1000 || info.Stat.Gid != 1000 {
		t.Fatalf("StatNoFollow(/app/keep.txt) = %+v, %v", info, err)
	}
	f, err := v.OpenNoFollow("/app/keep.txt")
	if err != nil {
		t.Fatalf("OpenNoFollow(0000 file): %v", err)
	}
	body, readErr := io.ReadAll(f)
	_ = f.Close()
	if readErr != nil || string(body) != "secret" {
		t.Fatalf("OpenNoFollow body = %q, err = %v", body, readErr)
	}
	if _, err := v.OpenNoFollow("/app/link"); !errors.Is(err, unix.ELOOP) {
		t.Fatalf("OpenNoFollow(symlink) = %v, want ELOOP", err)
	}

	// FROM scratch empty view emits only "/".
	scratch, err := OpenView(host, nil, false, nil)
	if err != nil {
		t.Fatalf("OpenView scratch: %v", err)
	}
	defer scratch.Close()
	got = nil
	if err := scratch.WalkTree("/", func(rel string, mode os.FileMode, linkname string) error {
		got = append(got, walkedItem{path: rel, kind: classifyMode(mode), link: linkname})
		return nil
	}); err != nil {
		t.Fatalf("WalkTree scratch: %v", err)
	}
	if !slices.Equal(got, []walkedItem{{path: "/", kind: "dir"}}) {
		t.Fatalf("WalkTree scratch = %+v, want [/]", got)
	}
}

func TestViewWalkEntriesSkipDirContract(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	t.Cleanup(func() { _ = host.Close() })

	layerDir := filepath.Join(dataDir, "layer")
	if err := os.MkdirAll(layerDir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := Apply(host, layerDir, bytes.NewReader(buildTar(t, []tarEntry{
		{hdr: tar.Header{Name: "a/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "a/1.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "one"},
		{hdr: tar.Header{Name: "a/2.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "two"},
		{hdr: tar.Header{Name: "b/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "b/keep.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "keep"},
		{hdr: tar.Header{Name: "c/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "c/skipped.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "skip"},
		{hdr: tar.Header{Name: "d/", Typeflag: tar.TypeDir, Mode: 0o755}},
		{hdr: tar.Header{Name: "d/after.txt", Typeflag: tar.TypeReg, Mode: 0o644}, body: "after"},
	}))); err != nil {
		t.Fatalf("Apply: %v", err)
	}

	v, err := OpenView(host, []string{layerDir}, false, nil)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer v.Close()

	// Returning fs.SkipDir on a non-directory ("/a/1.txt") skips only the
	// remaining entries in "/a" ("/a/2.txt") and continues to "/b", "/c", "/d";
	// returning fs.SkipDir on a directory ("/c") skips only "/c"'s descendants.
	var visited []string
	if err := v.WalkEntries("/", func(info *EntryInfo) error {
		visited = append(visited, info.Path)
		if info.Path == "/a/1.txt" || info.Path == "/c" {
			return fs.SkipDir
		}
		return nil
	}); err != nil {
		t.Fatalf("WalkEntries SkipDir: %v", err)
	}
	want := []string{"/", "/a", "/a/1.txt", "/b", "/b/keep.txt", "/c", "/d", "/d/after.txt"}
	if !slices.Equal(visited, want) {
		t.Fatalf("WalkEntries SkipDir visited = %v, want %v", visited, want)
	}

	// Returning fs.SkipAll stops the entire walk immediately.
	visited = nil
	if err := v.WalkEntries("/", func(info *EntryInfo) error {
		visited = append(visited, info.Path)
		if info.Path == "/a/1.txt" {
			return fs.SkipAll
		}
		return nil
	}); err != nil {
		t.Fatalf("WalkEntries SkipAll: %v", err)
	}
	if !slices.Equal(visited, []string{"/", "/a", "/a/1.txt"}) {
		t.Fatalf("WalkEntries SkipAll visited = %v, want [/ /a /a/1.txt]", visited)
	}
}

func BenchmarkViewWalkTree(b *testing.B) {
	dataDir := b.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		b.Fatalf("OpenHost: %v", err)
	}
	b.Cleanup(func() { _ = host.Close() })

	var layers []string
	for l := range 4 {
		dir := filepath.Join(dataDir, fmt.Sprintf("layer-%d", l))
		if err := os.MkdirAll(dir, 0o755); err != nil {
			b.Fatalf("MkdirAll: %v", err)
		}
		var entries []tarEntry
		for d := range 5 {
			entries = append(entries, tarEntry{
				hdr: tar.Header{Name: fmt.Sprintf("d%d/", d), Typeflag: tar.TypeDir, Mode: 0o755},
			})
			for f := range 25 {
				entries = append(entries, tarEntry{
					hdr:  tar.Header{Name: fmt.Sprintf("d%d/l%d_f%02d.txt", d, l, f), Typeflag: tar.TypeReg, Mode: 0o644},
					body: "payload",
				})
			}
		}
		if err := Apply(host, dir, bytes.NewReader(buildTar(b, entries))); err != nil {
			b.Fatalf("Apply layer %d: %v", l, err)
		}
		layers = append(layers, dir)
	}

	v, err := OpenView(host, layers, false, nil)
	if err != nil {
		b.Fatalf("OpenView: %v", err)
	}
	defer v.Close()

	b.ResetTimer()
	for b.Loop() {
		count := 0
		if err := v.WalkTree("/", func(string, os.FileMode, string) error {
			count++
			return nil
		}); err != nil {
			b.Fatalf("WalkTree: %v", err)
		}
		if count < 500 {
			b.Fatalf("unexpected entry count %d", count)
		}
	}
}
