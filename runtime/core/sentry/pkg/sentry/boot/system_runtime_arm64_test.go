//go:build (linux || android) && arm64

package boot

import (
	"bytes"
	"debug/elf"
	"errors"
	"io"
	"os"
	"path"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func readResource(t *testing.T, resources assets.Resources, name string) []byte {
	t.Helper()
	raw, err := resources.OpenFD(name)
	if err != nil {
		t.Fatal(err)
	}
	file := os.NewFile(uintptr(raw), name)
	defer func() { _ = file.Close() }()
	data, err := io.ReadAll(file)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func TestRuntimeResourceMounts(t *testing.T) {
	bootProbePlatform{}.stageDecorFSRoot(t, false, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		fs := runtime.Kernel.VFS()
		root := runtime.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		resources := assets.New(nil)
		var walk func(string)
		walk = func(directory string) {
			entries, err := resources.ReadDir(directory)
			if err != nil {
				t.Fatal(err)
			}
			for _, entry := range entries {
				name := path.Join(directory, entry.Name)
				// 字面路径就是 guest 契约：常量跟着实现一起漂移时，这里必须失败。
				target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/mnt/asl/" + name)}
				if entry.Mode.IsDir() {
					stat, err := fs.StatAt(ctx, runtime.SetupCreds, target, &vfs.StatOptions{})
					if err != nil || stat.Mode != linux.ModeDirectory|0o555 {
						t.Fatalf("resource dir %s: mode=%#o err=%v, want dir 0555", name, stat.Mode, err)
					}
					walk(name)
					continue
				}
				if entry.Name == ".metadata" {
					if _, err := fs.StatAt(ctx, runtime.SetupCreds, target, &vfs.StatOptions{}); !errors.Is(err, linuxerr.ENOENT) {
						t.Fatalf("hidden metadata %s visible: err=%v", name, err)
					}
					continue
				}
				original := readResource(t, resources, name)
				file, err := fs.OpenAt(ctx, runtime.SetupCreds, target, &vfs.OpenOptions{Flags: linux.O_RDONLY})
				if err != nil {
					t.Fatalf("resource %s: %v", name, err)
				}
				copy := make([]byte, len(original))
				n, err := file.PRead(ctx, usermem.BytesIOSequence(copy), 0, vfs.ReadOptions{})
				file.DecRef(ctx)
				if err != nil || n != int64(len(original)) || !bytes.Equal(copy, original) {
					t.Fatalf("resource tree differs at %s: n=%d err=%v", name, n, err)
				}
			}
		}
		walk(".")
		for _, legacy := range []string{"/mnt/asl/init", "/mnt/asl/docker"} {
			if _, err := fs.StatAt(ctx, runtime.SetupCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(legacy)}, &vfs.StatOptions{}); !errors.Is(err, linuxerr.ENOENT) {
				t.Fatalf("unexpected legacy entry %s in container: err=%v", legacy, err)
			}
		}
		for _, check := range []struct {
			path string
			mode uint16
		}{
			{path: "/mnt/asl/opt/init/tini", mode: linux.ModeRegular | 0o555},
			{path: "/mnt/asl/opt/xta64/boot", mode: linux.ModeRegular | 0o555},
			{path: "/mnt/asl/opt/glibc/lib/libc.so.6", mode: linux.ModeRegular | 0o555},
			{path: "/mnt/asl/opt/glibc/SHA256SUMS", mode: linux.ModeRegular | 0o444},
		} {
			stat, err := fs.StatAt(ctx, runtime.SetupCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(check.path)}, &vfs.StatOptions{})
			if err != nil || stat.Mode != check.mode {
				t.Fatalf("%s stat mode=%#o err=%v, want %#o", check.path, stat.Mode, err, check.mode)
			}
		}
		target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/mnt/asl/opt/xta64/boot")}
		if _, err := fs.OpenAt(ctx, runtime.SetupCreds, target, &vfs.OpenOptions{Flags: linux.O_WRONLY}); !errors.Is(err, linuxerr.EROFS) {
			t.Fatalf("resource write: %v", err)
		}
	})
}

func TestBox64NativeRuntime(t *testing.T) {
	resources := assets.New(nil)
	file, err := elf.NewFile(bytes.NewReader(readResource(t, resources, "opt/xta64/boot")))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	paths, err := file.DynString(elf.DT_RPATH)
	wantRPATH := assets.GlibcLibraryPath + ":" + assets.OptMountPath + "/graphics/lib/xta64"
	if err != nil || len(paths) != 1 || paths[0] != wantRPATH {
		t.Fatalf("native runtime path: %q err=%v, want [%q]", paths, err, wantRPATH)
	}
	for _, program := range file.Progs {
		if program.Type != elf.PT_INTERP {
			continue
		}
		value, err := io.ReadAll(program.Open())
		if err != nil || strings.TrimRight(string(value), "\x00") != assets.GlibcLibraryPath+"/ld-linux-aarch64.so.1" {
			t.Fatalf("interpreter: %q err=%v", value, err)
		}
	}
	dependencies, err := file.DynString(elf.DT_NEEDED)
	if err != nil {
		t.Fatal(err)
	}
	entries, err := resources.ReadDir("opt/glibc/lib")
	if err != nil {
		t.Fatal(err)
	}
	present := make(map[string]bool)
	for _, entry := range entries {
		present[entry.Name] = true
	}
	// glibc 在首次 pthread_exit/取消时才 dlopen libgcc_s，它不会出现在 Box64 的 NEEDED 中。
	for _, name := range append(dependencies, "libgcc_s.so.1") {
		if !present[name] {
			t.Fatalf("missing native runtime dependency %q", name)
		}
	}
}
