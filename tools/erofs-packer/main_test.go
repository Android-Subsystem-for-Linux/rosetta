package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	erofs "github.com/erofs/go-erofs"
)

func TestPackDeterministicAndLayout(t *testing.T) {
	tmp := t.TempDir()
	treeDir := filepath.Join(tmp, "tree")
	if err := os.MkdirAll(filepath.Join(treeDir, "lib"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(treeDir, "empty-sub"), 0o755); err != nil {
		t.Fatal(err)
	}
	sandboxBacking := filepath.Join(tmp, "execroot-lib.so")
	if err := os.WriteFile(sandboxBacking, []byte("sandboxed-elf"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(sandboxBacking, filepath.Join(treeDir, "lib", "sandbox-file.so")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("libdemo.so", filepath.Join(treeDir, "lib", "libdemo-tree.so.1")); err != nil {
		t.Fatal(err)
	}
	treeLink := filepath.Join(tmp, "tree-link")
	if err := os.Symlink(treeDir, treeLink); err != nil {
		t.Fatal(err)
	}
	toolPath := filepath.Join(tmp, "tool")
	if err := os.WriteFile(toolPath, []byte("#!/bin/sh\necho hi\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	largeLib := bytes.Repeat([]byte("A"), 20*1024)
	if err := os.WriteFile(filepath.Join(treeDir, "lib", "libdemo.so"), largeLib, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(treeDir, "README.txt"), []byte("hello"), 0o600); err != nil {
		t.Fatal(err)
	}
	manifestPath := filepath.Join(tmp, "manifest.json")
	if err := os.WriteFile(manifestPath, []byte(`{"executables":["bin/tool"],"symlinks":{"bin/tool-alias":"tool"}}`), 0o600); err != nil {
		t.Fatal(err)
	}

	spec := imageSpec{
		BlockSize: 16384,
		Layers: []layerSpec{
			{
				Prefix:             "opt/demo",
				Files:              [][2]string{{toolPath, "bin/tool"}},
				Trees:              [][2]string{{treeLink, ""}},
				Manifests:          []string{manifestPath},
				ExecutablePrefixes: []string{"lib/"},
				Symlinks:           map[string]string{"lib/libdemo.so.1": "libdemo.so"},
			},
		},
		EmptyDirs: []string{"run/empty"},
	}
	specBytes, err := json.Marshal(spec)
	if err != nil {
		t.Fatal(err)
	}
	specPath := filepath.Join(tmp, "spec.json")
	if err := os.WriteFile(specPath, specBytes, 0o600); err != nil {
		t.Fatal(err)
	}

	out1 := filepath.Join(tmp, "out1.erofs")
	out2 := filepath.Join(tmp, "out2.erofs")
	if err := packFromSpec(specPath, out1); err != nil {
		t.Fatal(err)
	}
	if err := packFromSpec(specPath, out2); err != nil {
		t.Fatal(err)
	}
	raw1, err := os.ReadFile(out1)
	if err != nil {
		t.Fatal(err)
	}
	raw2, err := os.ReadFile(out2)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(raw1, raw2) {
		t.Fatal("non-deterministic EROFS output across repeated runs")
	}

	// Verify superblock magic (0xe0f5e1e2) and 16 KiB block size bits (14).
	if got := binary.LittleEndian.Uint32(raw1[1024:1028]); got != 0xe0f5e1e2 {
		t.Fatalf("superblock magic=%#x, want 0xe0f5e1e2", got)
	}
	if got := raw1[1024+12]; got != 14 {
		t.Fatalf("blksize_bits=%d, want 14 (16 KiB)", got)
	}

	img, err := erofs.Open(bytes.NewReader(raw1))
	if err != nil {
		t.Fatal(err)
	}
	for _, check := range []struct {
		p    string
		mode fs.FileMode
	}{
		{p: ".", mode: fs.ModeDir | 0o555},
		{p: "opt", mode: fs.ModeDir | 0o555},
		{p: "opt/demo", mode: fs.ModeDir | 0o555},
		{p: "opt/demo/bin", mode: fs.ModeDir | 0o555},
		{p: "opt/demo/bin/tool", mode: 0o555},
		{p: "opt/demo/lib/libdemo.so", mode: 0o555},
		{p: "opt/demo/lib/sandbox-file.so", mode: 0o555},
		{p: "opt/demo/README.txt", mode: 0o444},
		{p: "opt/demo/empty-sub", mode: fs.ModeDir | 0o555},
		{p: "run", mode: fs.ModeDir | 0o555},
		{p: "run/empty", mode: fs.ModeDir | 0o555},
	} {
		info, err := fs.Stat(img, check.p)
		if err != nil {
			t.Fatalf("stat %q: %v", check.p, err)
		}
		if got := info.Mode().Type() | info.Mode().Perm(); got != check.mode {
			t.Fatalf("%q mode=%v (%#o), want %v (%#o)", check.p, got, got, check.mode, check.mode)
		}
		if st, ok := info.Sys().(*erofs.Stat); !ok || st.Mode != check.mode {
			t.Fatalf("%q stat=%#v, want mode %v", check.p, info.Sys(), check.mode)
		}
	}
	gotLib, err := fs.ReadFile(img, "opt/demo/lib/libdemo.so")
	if err != nil || !bytes.Equal(gotLib, largeLib) {
		t.Fatalf("read large lib: len=%d err=%v", len(gotLib), err)
	}
	gotSandboxed, err := fs.ReadFile(img, "opt/demo/lib/sandbox-file.so")
	if err != nil || string(gotSandboxed) != "sandboxed-elf" {
		t.Fatalf("read sandbox-file.so: got=%q err=%v", string(gotSandboxed), err)
	}
	entries, err := fs.ReadDir(img, "run/empty")
	if err != nil || len(entries) != 0 {
		t.Fatalf("run/empty entries=%v err=%v, want empty", entries, err)
	}
	rl, ok := img.(interface{ ReadLink(string) (string, error) })
	if !ok {
		t.Fatal("go-erofs fs does not implement ReadLink")
	}
	for link, want := range map[string]string{
		"opt/demo/bin/tool-alias":        "tool",
		"opt/demo/lib/libdemo.so.1":      "libdemo.so",
		"opt/demo/lib/libdemo-tree.so.1": "libdemo.so",
	} {
		got, err := rl.ReadLink(link)
		if err != nil || got != want {
			t.Fatalf("readlink %q=%q err=%v, want %q", link, got, err, want)
		}
	}
}

func TestPackRejectsInvalidInputs(t *testing.T) {
	tmp := t.TempDir()
	f := filepath.Join(tmp, "a")
	if err := os.WriteFile(f, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name string
		spec imageSpec
	}{
		{
			name: "missing-exec",
			spec: imageSpec{
				Layers: []layerSpec{{Files: [][2]string{{f, "a"}}, Executables: []string{"ghost"}}},
			},
		},
		{
			name: "duplicate-file",
			spec: imageSpec{
				Layers: []layerSpec{
					{Files: [][2]string{{f, "a"}}},
					{Files: [][2]string{{f, "a"}}},
				},
			},
		},
		{
			name: "symlink-collision",
			spec: imageSpec{
				Layers: []layerSpec{{Files: [][2]string{{f, "a"}}, Symlinks: map[string]string{"a": "b"}}},
			},
		},
		{
			name: "file-dir-collision",
			spec: imageSpec{
				Layers:    []layerSpec{{Files: [][2]string{{f, "a"}}}},
				EmptyDirs: []string{"a"},
			},
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if _, err := buildPlan(tc.spec); err == nil {
				t.Fatalf("expected error for %s, got nil", tc.name)
			}
		})
	}
}
