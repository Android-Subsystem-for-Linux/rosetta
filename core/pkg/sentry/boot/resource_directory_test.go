//go:build linux

package boot

import (
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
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
	resourcePath := filepath.Join(filesDir, "assets/uncompressed")
	if entries, err := os.ReadDir(resourcePath); err != nil || len(entries) != 0 {
		t.Fatalf("host resource mountpoint: entries=%v err=%v", entries, err)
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
}
