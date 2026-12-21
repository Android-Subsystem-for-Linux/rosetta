//go:build (linux || android) && arm64

package boot

import (
	"bytes"
	"debug/elf"
	"errors"
	"io"
	"io/fs"
	"os"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/assets"
	goerofs "github.com/erofs/go-erofs"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func openPackagedEROFS(t *testing.T) (fs.FS, func()) {
	t.Helper()
	raw, err := assets.New(nil).OpenImageFD(mountspec.CoreImageName)
	if err != nil {
		t.Fatal(err)
	}
	file := os.NewFile(uintptr(raw), mountspec.CoreImageName)
	img, err := goerofs.Open(file)
	if err != nil {
		_ = file.Close()
		t.Fatal(err)
	}
	return img, func() { _ = file.Close() }
}

func TestRuntimeResourceMounts(t *testing.T) {
	img, closeImg := openPackagedEROFS(t)
	defer closeImg()

	bootProbePlatform{}.stageDecorFSRoot(t, false, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		root := runtime.rootMount.Root(ctx)
		defer root.DecRef(ctx)

		if err := fs.WalkDir(img, ".", func(name string, d fs.DirEntry, err error) error {
			if err != nil || name == "." {
				return err
			}
			// 字面路径就是 guest 契约：常量跟着实现一起漂移时，这里必须失败。
			target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/mnt/asl/" + name)}
			info, err := fs.Lstat(img, name)
			if err != nil {
				return err
			}
			stat, err := vfsObj.StatAt(ctx, runtime.RootCreds, target, &vfs.StatOptions{})
			if err != nil {
				t.Fatalf("resource %s stat: %v", name, err)
			}
			mode := info.Mode()
			switch {
			case mode.IsDir():
				if stat.Mode != linux.ModeDirectory|0o555 {
					t.Fatalf("resource dir %s: mode=%#o, want dir 0555", name, stat.Mode)
				}
			case mode&fs.ModeSymlink != 0:
				wantTarget, err := fs.ReadLink(img, name)
				if err != nil {
					t.Fatalf("image ReadLink(%s): %v", name, err)
				}
				gotTarget, err := vfsObj.ReadlinkAt(ctx, runtime.RootCreds, target)
				if err != nil || gotTarget != wantTarget {
					t.Fatalf("resource symlink %s = %q err=%v, want %q", name, gotTarget, err, wantTarget)
				}
			default:
				original, err := fs.ReadFile(img, name)
				if err != nil {
					t.Fatalf("image ReadFile(%s): %v", name, err)
				}
				file, err := vfsObj.OpenAt(ctx, runtime.RootCreds, target, &vfs.OpenOptions{Flags: linux.O_RDONLY})
				if err != nil {
					t.Fatalf("resource %s: %v", name, err)
				}
				got := make([]byte, len(original))
				n, err := file.PRead(ctx, usermem.BytesIOSequence(got), 0, vfs.ReadOptions{})
				file.DecRef(ctx)
				if err != nil || n != int64(len(original)) || !bytes.Equal(got, original) {
					t.Fatalf("resource tree differs at %s: n=%d err=%v", name, n, err)
				}
			}
			return nil
		}); err != nil {
			t.Fatal(err)
		}

		for _, legacy := range []string{"/mnt/asl/init", "/mnt/asl/docker"} {
			if _, err := vfsObj.StatAt(ctx, runtime.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(legacy)}, &vfs.StatOptions{}); !errors.Is(err, linuxerr.ENOENT) {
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
			stat, err := vfsObj.StatAt(ctx, runtime.RootCreds, &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(check.path)}, &vfs.StatOptions{})
			if err != nil || stat.Mode != check.mode {
				t.Fatalf("%s stat mode=%#o err=%v, want %#o", check.path, stat.Mode, err, check.mode)
			}
		}
		target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/mnt/asl/opt/xta64/boot")}
		if _, err := vfsObj.OpenAt(ctx, runtime.RootCreds, target, &vfs.OpenOptions{Flags: linux.O_WRONLY}); !errors.Is(err, linuxerr.EROFS) {
			t.Fatalf("resource write: %v", err)
		}
	})
}

func TestBox64NativeRuntime(t *testing.T) {
	img, closeImg := openPackagedEROFS(t)
	defer closeImg()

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
