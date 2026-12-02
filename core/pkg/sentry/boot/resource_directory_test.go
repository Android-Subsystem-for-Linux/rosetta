//go:build linux

package boot

import (
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type directoryResources struct {
	assets.Resources
	contents string
	opens    int
}

func (r *directoryResources) ReadDir(name string) ([]assets.Entry, error) {
	switch name {
	case ".":
		return []assets.Entry{{Name: "example", Mode: fs.ModeDir | 0o555}}, nil
	case "example":
		return []assets.Entry{{Name: "new.dir", Mode: fs.ModeDir | 0o555}}, nil
	case "example/new.dir":
		return []assets.Entry{{Name: "empty-extension", Mode: 0o444, Size: 3}}, nil
	default:
		return nil, fs.ErrNotExist
	}
}

func (r *directoryResources) OpenFD(name string) (int, error) {
	if name != "example/new.dir/empty-extension" {
		return -1, fs.ErrNotExist
	}
	r.opens++
	return unix.Open(r.contents, unix.O_RDONLY|unix.O_CLOEXEC, 0)
}

func TestArbitraryResourceDirectory(t *testing.T) {
	r := &directoryResources{contents: filepath.Join(t.TempDir(), "contents")}
	if err := os.WriteFile(r.contents, []byte("abc"), 0o600); err != nil {
		t.Fatal(err)
	}
	dataDir := t.TempDir()
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, r, dataDir)
	defer runtime.Close()
	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()
	root := runtime.decorfs.SourceRoot(ctx)
	defer root.DecRef(ctx)
	filesDir := filepath.Join(dataDir, "files")
	ordinary := filepath.Join(filesDir, "ordinary")
	if err := os.WriteFile(ordinary, []byte("host"), 0o600); err != nil {
		t.Fatal(err)
	}
	if stat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, decorFSProbePath(root, ordinary), &vfs.StatOptions{}); err != nil || stat.Size != 4 {
		t.Fatalf("ordinary file under filesDir: size=%d err=%v", stat.Size, err)
	}
	resourcePath := filepath.Join(dataDir, "assets")
	if _, err := os.Stat(resourcePath); !os.IsNotExist(err) {
		t.Fatalf("host resource mountpoint exists: %v", err)
	}
	dir, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(root, resourcePath), &vfs.OpenOptions{Flags: linux.O_DIRECTORY})
	if err != nil {
		t.Fatal(err)
	}
	var listed bool
	err = dir.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(entry vfs.Dirent) error {
		if entry.Name == "example" && entry.Type == linux.DT_DIR {
			listed = true
		}
		return nil
	}))
	dir.DecRef(ctx)
	if err != nil || !listed {
		t.Fatalf("listing %s: example=%t err=%v", resourcePath, listed, err)
	}
	target := decorFSProbePath(root, resourcePath+"/example/new.dir/empty-extension")
	stat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, target, &vfs.StatOptions{})
	if err != nil || stat.Size != 3 || stat.Mode != linux.ModeRegular|0o444 || r.opens != 0 {
		t.Fatalf("resource stat size=%d mode=%#o opens=%d err=%v", stat.Size, stat.Mode, r.opens, err)
	}
	for range 2 {
		file, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, target, &vfs.OpenOptions{})
		if err != nil {
			t.Fatal(err)
		}
		if statfs, err := file.StatFS(ctx); err != nil || statfs.Type != linux.V9FS_MAGIC {
			file.DecRef(ctx)
			t.Fatalf("mounted resource fstatfs: type=%#x err=%v", statfs.Type, err)
		}
		var data [3]byte
		n, err := file.Read(ctx, usermem.BytesIOSequence(data[:]), vfs.ReadOptions{})
		file.DecRef(ctx)
		if n != 3 || err != nil || string(data[:]) != "abc" || r.opens != 1 {
			t.Fatalf("resource read %q n=%d opens=%d err=%v", data, n, r.opens, err)
		}
	}
	// 新增文件只靠打包就出现在容器的资源根下，不需要为它新增挂载代码；
	// 容器里的打开复用源命名空间已取得的同一 inode 与 FD。
	if err := runtime.Stage("resource-probe", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	guest := runtime.rootMount.Root(ctx)
	defer guest.DecRef(ctx)
	file, err := vfsObj.OpenAt(ctx, runtime.SetupCreds,
		decorFSProbePath(guest, assets.MountPath+"/example/new.dir/empty-extension"), &vfs.OpenOptions{})
	if err != nil {
		t.Fatal(err)
	}
	var data [3]byte
	n, err := file.Read(ctx, usermem.BytesIOSequence(data[:]), vfs.ReadOptions{})
	file.DecRef(ctx)
	if n != 3 || err != nil || string(data[:]) != "abc" || r.opens != 1 {
		t.Fatalf("guest resource read %q n=%d opens=%d err=%v", data, n, r.opens, err)
	}
}

func TestRuntimeResourceMountOverrides(t *testing.T) {
	for _, destination := range []string{"/mnt", "/mnt/asl", "/mnt/asl/example/new.dir"} {
		t.Run(destination, func(t *testing.T) {
			mount := specs.Mount{Type: "tmpfs", Destination: destination}
			runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), true,
				&directoryResources{}, t.TempDir(), mount)
			defer runtime.Close()
			if err := runtime.Stage("resource-overmount", bootProbeStdio(t)); err != nil {
				t.Fatal(err)
			}
			ctx := runtime.Kernel.SupervisorContext()
			root := runtime.rootMount.Root(ctx)
			defer root.DecRef(ctx)
			file, err := runtime.Kernel.VFS().OpenAt(ctx, runtime.SetupCreds,
				decorFSProbePath(root, destination), &vfs.OpenOptions{Flags: linux.O_DIRECTORY})
			if err != nil {
				t.Fatal(err)
			}
			defer file.DecRef(ctx)
			if stat, err := file.StatFS(ctx); err != nil || stat.Type != linux.TMPFS_MAGIC {
				t.Fatalf("mount %s: type=%#x err=%v", destination, stat.Type, err)
			}
		})
	}
}

func TestResourceBindMount(t *testing.T) {
	dataDir := t.TempDir()
	initSource := filepath.Join(decorfs.ResourcePath(dataDir), "docker/docker-init")
	bind := specs.Mount{
		Type:        "bind",
		Source:      initSource,
		Destination: "/sbin/docker-init",
		Options:     []string{"bind", "ro"},
	}
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, dataDir, true, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		sourceRoot := runtime.decorfs.SourceRoot(ctx)
		defer sourceRoot.DecRef(ctx)
		guestRoot := runtime.rootMount.Root(ctx)
		defer guestRoot.DecRef(ctx)
		srcStat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, decorFSProbePath(sourceRoot, initSource), &vfs.StatOptions{})
		if err != nil {
			t.Fatal(err)
		}
		dstStat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.StatOptions{})
		if err != nil {
			t.Fatal(err)
		}
		if srcStat.DevMajor != dstStat.DevMajor || srcStat.DevMinor != dstStat.DevMinor || srcStat.Ino != dstStat.Ino {
			t.Fatalf("source %d:%d/%d, guest %d:%d/%d", srcStat.DevMajor, srcStat.DevMinor, srcStat.Ino, dstStat.DevMajor, dstStat.DevMinor, dstStat.Ino)
		}
		if dstStat.Mode != linux.ModeRegular|0o555 {
			t.Fatalf("docker-init mode=%#o, want regular 0555", dstStat.Mode)
		}
		file, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		var magic [4]byte
		n, err := file.PRead(ctx, usermem.BytesIOSequence(magic[:]), 0, vfs.ReadOptions{})
		file.DecRef(ctx)
		if err != nil || n != 4 || string(magic[:]) != "\x7fELF" {
			t.Fatalf("docker-init header=%x n=%d err=%v", magic, n, err)
		}
		if _, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("writable open err=%v, want EROFS", err)
		}
	}, bind)

	rwBind := specs.Mount{
		Type:        "bind",
		Source:      initSource,
		Destination: "/sbin/docker-init",
		Options:     []string{"bind", "rw"},
	}
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, assets.New(nil), dataDir, rwBind)
	defer runtime.Close()
	if err := runtime.Stage("rw-resource-bind", bootProbeStdio(t)); err == nil {
		t.Fatal("writable resource bind succeeded")
	}
}
