//go:build (linux || android) && arm64

package boot

import (
	"bytes"
	"debug/elf"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"path/filepath"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/binfmt"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/xta64"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func TestRuntimeResourceBind(t *testing.T) {
	dataDir := t.TempDir()
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, dataDir, false, func(r *Runtime, _ string) {
		ctx := r.Kernel.SupervisorContext()
		stat := func(root vfs.VirtualDentry, name string) linux.Statx {
			t.Helper()
			s, err := r.Kernel.VFS().StatAt(ctx, r.SetupCreds, decorFSProbePath(root, name), &vfs.StatOptions{})
			if err != nil {
				t.Fatal(err)
			}
			return s
		}
		source := r.decorfs.SourceRoot(ctx)
		defer source.DecRef(ctx)
		guest := r.rootMount.Root(ctx)
		defer guest.DecRef(ctx)
		// 字面路径就是契约：常量跟着实现一起漂移时，这里必须失败。
		for _, name := range []string{"xta64/boot", "sysroot/lib/libc.so.6", "docker/docker-init"} {
			src := stat(source, filepath.Join(dataDir, "assets", name))
			dst := stat(guest, "/mnt/asl/"+name)
			if src.DevMajor != dst.DevMajor || src.DevMinor != dst.DevMinor || src.Ino != dst.Ino {
				t.Fatalf("%s: source %d:%d/%d, guest %d:%d/%d", name,
					src.DevMajor, src.DevMinor, src.Ino, dst.DevMajor, dst.DevMinor, dst.Ino)
			}
		}
	})
}

func TestRuntimeResourceMounts(t *testing.T) {
	for _, readonly := range []bool{false, true} {
		t.Run(fmt.Sprintf("readonly-root=%t", readonly), func(t *testing.T) {
			var hostCache string
			bootProbePlatform{}.stageDecorFSRoot(t, readonly, func(runtime *Runtime, hostRoot string) {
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
						if entry.Mode.IsDir() {
							walk(name)
							continue
						}
						original, err := resources.ReadFile(name)
						if err != nil {
							t.Fatal(err)
						}
						target := &vfs.PathOperation{Root: root, Start: root,
							Path: fspath.Parse(assets.MountPath + "/" + name)}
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
						if _, err := os.Stat(hostRoot + assets.MountPath + "/" + name); !os.IsNotExist(err) {
							t.Fatalf("host resource copy %s: %v", name, err)
						}
					}
				}
				walk(".")
				for _, name := range []string{
					xta64.LoaderPath,
					assets.SysrootLibraryPath + "/libc.so.6",
					assets.SysrootLibraryPath + "/ld-linux-aarch64.so.1",
					assets.MountPath + "/docker/docker-init",
				} {
					target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(name), FollowFinalSymlink: true}
					file, err := fs.OpenAt(ctx, runtime.SetupCreds, target, &vfs.OpenOptions{Flags: linux.O_RDONLY})
					if err != nil {
						t.Fatalf("resource %s: %v", name, err)
					}
					var magic [4]byte
					n, err := file.PRead(ctx, usermem.BytesIOSequence(magic[:]), 0, vfs.ReadOptions{})
					file.DecRef(ctx)
					if err != nil || n != 4 || !bytes.Equal(magic[:], []byte{0x7f, 'E', 'L', 'F'}) {
						t.Fatalf("resource content %s: %x n=%d err=%v", name, magic, n, err)
					}
					file, err = fs.OpenAt(ctx, runtime.SetupCreds, target, &vfs.OpenOptions{Flags: linux.O_WRONLY})
					if file != nil {
						file.DecRef(ctx)
					}
					if !errors.Is(err, linuxerr.EROFS) {
						t.Fatalf("resource write %s: %v", name, err)
					}
				}
				if _, err := os.Stat(hostRoot + xta64.Box64CachePath); !os.IsNotExist(err) {
					t.Fatalf("runtime prepared cache path: %v", err)
				}
				err := fs.MkdirAllAt(ctx, xta64.Box64CachePath, root, runtime.SetupCreds,
					&vfs.MkdirOptions{Mode: 0o755}, true)
				if readonly {
					if !errors.Is(err, linuxerr.EROFS) {
						t.Fatalf("cache mkdir on readonly root: %v", err)
					}
					return
				}
				if err != nil {
					t.Fatal(err)
				}
				cache := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(xta64.Box64CachePath + "/probe")}
				file, err := fs.OpenAt(ctx, runtime.SetupCreds, cache, &vfs.OpenOptions{Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_EXCL, Mode: 0o600})
				if err != nil {
					t.Fatal(err)
				}
				content := []byte("cached")
				n, err := file.Write(ctx, usermem.BytesIOSequence(content), vfs.WriteOptions{})
				file.DecRef(ctx)
				if err != nil || n != int64(len(content)) {
					t.Fatalf("cache write: n=%d err=%v", n, err)
				}
				hostCache = hostRoot + xta64.Box64CachePath + "/probe"
			}, specs.Mount{Type: "sysfs", Destination: "/sys", Options: []string{"ro"}})
			if !readonly {
				content, err := os.ReadFile(hostCache)
				if err != nil || string(content) != "cached" {
					t.Fatalf("host cache after Kernel shutdown: %q err=%v", content, err)
				}
			}
		})
	}
}

func TestBox64InterpreterAndLoadSegments(t *testing.T) {
	data, err := assets.New(nil).ReadFile("xta64/boot")
	if err != nil {
		t.Fatal(err)
	}
	file, err := elf.NewFile(bytes.NewReader(data))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	if file.Machine != elf.EM_AARCH64 {
		t.Fatalf("unexpected asset architecture: %v", file.Machine)
	}
	paths, err := file.DynString(elf.DT_RPATH)
	if err != nil || len(paths) != 1 || paths[0] != assets.SysrootLibraryPath {
		t.Fatalf("native runtime path: %q err=%v", paths, err)
	}
	paths, err = file.DynString(elf.DT_RUNPATH)
	if err != nil || len(paths) != 0 {
		t.Fatalf("unexpected RUNPATH overrides RPATH: %q err=%v", paths, err)
	}
	dependencies, err := file.DynString(elf.DT_NEEDED)
	if err != nil {
		t.Fatal(err)
	}
	for _, name := range dependencies {
		if _, err := assets.New(nil).ReadFile("sysroot/lib/" + name); err != nil {
			t.Fatalf("missing native runtime dependency %q: %v", name, err)
		}
	}
	// glibc 在首次 pthread_exit/取消时才 dlopen,不会出现在 Box64 的 NEEDED 中。
	if _, err := assets.New(nil).ReadFile("sysroot/lib/libgcc_s.so.1"); err != nil {
		t.Fatalf("missing native pthread unwind runtime: %v", err)
	}
	var end uint64
	for _, program := range file.Progs {
		switch program.Type {
		case elf.PT_INTERP:
			value, err := io.ReadAll(program.Open())
			if err != nil || strings.TrimRight(string(value), "\x00") != assets.SysrootLibraryPath+"/ld-linux-aarch64.so.1" {
				t.Fatalf("interpreter: %q err=%v", value, err)
			}
		case elf.PT_LOAD:
			if program.Filesz > program.Memsz || program.Off+program.Filesz > uint64(len(data)) ||
				program.Vaddr < end || program.Off%program.Align != program.Vaddr%program.Align {
				t.Fatalf("invalid or overlapping load segment: %+v", program.ProgHeader)
			}
			end = program.Vaddr + program.Memsz
		}
	}
}

func TestBox64SystemRulePreservesGuestLibrarySearchEnvironment(t *testing.T) {
	registry := binfmt.NewRegistry()
	if err := installSystemFormats(registry); err != nil {
		t.Fatal(err)
	}
	header := make([]byte, 256)
	copy(header, []byte{0x7f, 'E', 'L', 'F', 2, 1, 1})
	header[16], header[18] = 2, 0x3e
	match, err := registry.Match(nil, header, "/bin/guest", []string{"guest"}, nil)
	if err != nil || match == nil || match.Interpreter != xta64.LoaderPath {
		t.Fatalf("x64 format: %+v, %v", match, err)
	}
	for _, addition := range match.EnvAdd {
		if strings.HasPrefix(addition, "LD_LIBRARY_PATH=") {
			t.Fatalf("native loader must not overwrite guest library search: %q", addition)
		}
	}
}
