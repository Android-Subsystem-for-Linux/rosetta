//go:build linux

package boot

import (
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/decorfs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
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
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, r, t.TempDir())
	defer runtime.Close()
	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()
	mount, err := vfsObj.MountDisconnected(ctx, runtime.SetupCreds, "", decorfs.Name, &vfs.MountOptions{
		ReadOnly: true, GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true, InternalData: runtime.decorfs.PrepareResourceMount("example"),
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer mount.DecRef(ctx)
	root := vfs.MakeVirtualDentry(mount, mount.Root())
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("new.dir/empty-extension")}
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
