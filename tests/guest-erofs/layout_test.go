package guesterofs_test

import (
	"bytes"
	"debug/elf"
	"encoding/binary"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/mountspec"
	goerofs "github.com/erofs/go-erofs"
)

const (
	coreErofsRunfile      = "_main/guest/core.erofs"
	inferenceErofsRunfile = "_main/guest/inference/inference.erofs"
)

func readEROFSRunfile(t *testing.T, runfile string) []byte {
	t.Helper()
	for _, env := range []string{"TEST_SRCDIR", "RUNFILES_DIR"} {
		if base := os.Getenv(env); base != "" {
			cand := filepath.Join(base, runfile)
			data, err := os.ReadFile(cand)
			if err == nil {
				return data
			}
			if !errors.Is(err, fs.ErrNotExist) {
				t.Fatalf("read %s: %v", cand, err)
			}
		}
	}
	t.Fatalf("erofs runfile %q not found in TEST_SRCDIR/RUNFILES_DIR", runfile)
	return nil
}

func readCoreEROFS(t *testing.T) []byte {
	t.Helper()
	return readEROFSRunfile(t, coreErofsRunfile)
}

func TestPackagedEROFSLayoutAndModes(t *testing.T) {
	const (
		superblockOffset = 1024
		erofsMagicV1     = 0xe0f5e1e2
		blockSizeBits16K = 14
	)
	packagedImage := readCoreEROFS(t)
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
		{path: "opt/init", mode: fs.ModeDir | 0o555},
		{path: "opt/glibc", mode: fs.ModeDir | 0o555},
		{path: "opt/xta64", mode: fs.ModeDir | 0o555},
		{path: "opt/init/tini", mode: 0o555},
		{path: "opt/glibc/SHA256SUMS", mode: 0o444},
		{path: "opt/glibc/lib/libc.so.6", mode: 0o555},
		{path: "opt/glibc/lib/ld-linux-aarch64.so.1", mode: 0o555},
		{path: "opt/xta64/boot", mode: 0o555},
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

	// core.erofs no longer bakes /mnt/asl/run/* or optional feature payloads.
	for _, absent := range []string{
		"run",
		"run/pulse",
		"run/display",
		"run/xdg",
		"opt/audio",
		"opt/codec",
		"opt/graphics",
		"opt/inference",
	} {
		if _, err := fs.Lstat(img, absent); !errors.Is(err, fs.ErrNotExist) {
			t.Fatalf("Lstat(%q) err=%v, want fs.ErrNotExist", absent, err)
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

func TestBox64NativeRuntime(t *testing.T) {
	img, err := goerofs.Open(bytes.NewReader(readCoreEROFS(t)))
	if err != nil {
		t.Fatalf("goerofs.Open: %v", err)
	}

	bootBytes, err := fs.ReadFile(img, "opt/xta64/boot")
	if err != nil {
		t.Fatal(err)
	}
	file, err := elf.NewFile(bytes.NewReader(bootBytes))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	paths, err := file.DynString(elf.DT_RPATH)
	wantRPATH := mountspec.GlibcLibraryPath + ":" + mountspec.OptMountPath + "/graphics/lib/xta64"
	if err != nil || len(paths) != 1 || paths[0] != wantRPATH {
		t.Fatalf("native runtime path: %q err=%v, want [%q]", paths, err, wantRPATH)
	}
	for _, program := range file.Progs {
		if program.Type != elf.PT_INTERP {
			continue
		}
		value, err := io.ReadAll(program.Open())
		if err != nil || strings.TrimRight(string(value), "\x00") != mountspec.GlibcLibraryPath+"/ld-linux-aarch64.so.1" {
			t.Fatalf("interpreter: %q err=%v", value, err)
		}
	}
	dependencies, err := file.DynString(elf.DT_NEEDED)
	if err != nil {
		t.Fatal(err)
	}
	entries, err := fs.ReadDir(img, "opt/glibc/lib")
	if err != nil {
		t.Fatal(err)
	}
	present := make(map[string]bool)
	for _, entry := range entries {
		present[entry.Name()] = true
	}
	// glibc 在首次 pthread_exit/取消时才 dlopen libgcc_s，它不会出现在 Box64 的 NEEDED 中。
	for _, name := range append(dependencies, "libgcc_s.so.1") {
		if !present[name] {
			t.Fatalf("missing native runtime dependency %q", name)
		}
	}
}

func TestInferenceEROFSLayout(t *testing.T) {
	const (
		superblockOffset = 1024
		erofsMagicV1     = 0xe0f5e1e2
		blockSizeBits16K = 14
	)
	raw := readEROFSRunfile(t, inferenceErofsRunfile)
	if len(raw) < superblockOffset+16 {
		t.Fatalf("inference.erofs too small: %d bytes", len(raw))
	}
	if magic := binary.LittleEndian.Uint32(raw[superblockOffset:]); magic != erofsMagicV1 {
		t.Fatalf("superblock magic=%#x, want %#x", magic, erofsMagicV1)
	}
	if bits := raw[superblockOffset+12]; bits != blockSizeBits16K {
		t.Fatalf("blkszbits=%d, want %d (16 KiB)", bits, blockSizeBits16K)
	}

	img, err := goerofs.Open(bytes.NewReader(raw))
	if err != nil {
		t.Fatalf("goerofs.Open: %v", err)
	}
	agentsInfo, err := fs.Lstat(img, "AGENTS.md")
	if err != nil {
		t.Fatalf("Lstat(AGENTS.md): %v", err)
	}
	if got := agentsInfo.Mode().Type() | agentsInfo.Mode().Perm(); got != 0o444 {
		t.Fatalf("AGENTS.md mode=%v (%#o), want 0444", got, got)
	}
	content, err := fs.ReadFile(img, "AGENTS.md")
	if err != nil {
		t.Fatalf("ReadFile(AGENTS.md): %v", err)
	}
	if !strings.Contains(string(content), "unix:///mnt/asl/run/inference/grpc.sock") {
		t.Fatal("AGENTS.md missing gRPC endpoint documentation")
	}
	for _, link := range []string{"CLAUDE.md", "README.md"} {
		info, err := fs.Lstat(img, link)
		if err != nil {
			t.Fatalf("Lstat(%q): %v", link, err)
		}
		if info.Mode()&fs.ModeSymlink == 0 {
			t.Fatalf("%s mode=%v, want symlink", link, info.Mode())
		}
		target, err := fs.ReadLink(img, link)
		if err != nil {
			t.Fatalf("ReadLink(%q): %v", link, err)
		}
		if target != "AGENTS.md" {
			t.Fatalf("ReadLink(%q) = %q, want AGENTS.md", link, target)
		}
	}
}
