//go:build (linux || android) && arm64

package guesterofs_test

import (
	"bytes"
	"errors"
	"io/fs"
	"os"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot/boottest"
	goerofs "github.com/erofs/go-erofs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func stageRuntimeWithCoreEROFS(t *testing.T, coreBytes []byte) *boot.Runtime {
	t.Helper()
	root := t.TempDir()
	if err := os.WriteFile(root+"/hello", []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{
			User: specs.User{UID: 0, GID: 0},
			Cwd:  "/",
			Args: []string{"/hello"},
		},
		Root: &specs.Root{Path: root},
		Mounts: []specs.Mount{
			{Type: "proc", Source: "proc", Destination: "/proc"},
			{Type: "tmpfs", Source: "tmpfs", Destination: "/dev", Options: []string{"nosuid", "strictatime", "mode=755", "size=65536k"}},
			{Type: "devpts", Source: "devpts", Destination: "/dev/pts"},
			{Type: "tmpfs", Source: "tmpfs", Destination: "/tmp"},
		},
	}
	sources, err := boot.SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	resources := assets.NewMemory(map[string][]byte{
		mountspec.CoreImageName: coreBytes,
	})
	runtime, err := boot.New(boottest.StubPlatform{Name: "guest-erofs-probe"}, spec, 1, nil, resources, t.TempDir(), sources)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(runtime.Close)

	var stdio [3]int
	for i := range stdio {
		fd, err := unix.Open("/dev/null", unix.O_RDWR|unix.O_CLOEXEC, 0)
		if err != nil {
			t.Fatal(err)
		}
		stdio[i] = fd
		t.Cleanup(func() { _ = unix.Close(fd) })
	}
	if err := runtime.Stage("guest-erofs-probe", stdio); err != nil {
		t.Fatal(err)
	}
	return runtime
}

func TestRuntimeResourceMounts(t *testing.T) {
	coreBytes := readCoreEROFS(t)
	img, err := goerofs.Open(bytes.NewReader(coreBytes))
	if err != nil {
		t.Fatalf("goerofs.Open: %v", err)
	}

	runtime := stageRuntimeWithCoreEROFS(t, coreBytes)
	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()
	mns := runtime.RootMountNamespace()
	if mns == nil {
		t.Fatal("RootMountNamespace returned nil after Stage")
	}
	defer mns.DecRef(ctx)
	root := mns.Root(ctx)
	defer root.DecRef(ctx)

	if err := fs.WalkDir(img, ".", func(name string, _ fs.DirEntry, err error) error {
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
}
