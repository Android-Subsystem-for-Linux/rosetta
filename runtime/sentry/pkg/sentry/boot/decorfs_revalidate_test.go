//go:build linux || android

package boot

import (
	"os"
	"path/filepath"
	"testing"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func TestDecorFSRevalidationInvalidatesReplacedAncestors(t *testing.T) {
	hostRoot := t.TempDir()
	directory := filepath.Join(hostRoot, "directory")
	if err := os.Mkdir(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(directory, "file"), []byte("old"), 0o600); err != nil {
		t.Fatal(err)
	}
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)
		path := decorFSProbePath(root, "/directory/file")
		if err := fs.SetStatAt(ctx, runtime.SetupCreds, path, &vfs.SetStatOptions{
			Stat: linux.Statx{Mask: linux.STATX_UID | linux.STATX_GID, UID: 42, GID: 43},
		}); err != nil {
			t.Fatal(err)
		}
		before, err := fs.StatAt(ctx, runtime.SetupCreds, path, &vfs.StatOptions{})
		if err != nil || before.UID != 42 || before.GID != 43 {
			t.Fatalf("initial attributes: %+v, %v", before, err)
		}
		if err := os.Rename(directory, directory+"-held"); err != nil {
			t.Fatal(err)
		}
		if err := os.Mkdir(directory, 0o700); err != nil {
			t.Fatal(err)
		}
		content := []byte("replacement")
		if err := os.WriteFile(filepath.Join(directory, "file"), content, 0o640); err != nil {
			t.Fatal(err)
		}
		for range 3 {
			after, err := fs.StatAt(ctx, runtime.SetupCreds, path, &vfs.StatOptions{})
			if err != nil || after.Ino == before.Ino || after.Size != uint64(len(content)) ||
				after.UID != 0 || after.GID != 0 || after.Mode&0o777 != 0o640 {
				t.Fatalf("replacement reused stale attributes: before=%+v after=%+v err=%v", before, after, err)
			}
		}
	})
}

func TestDecorFSRevalidationDetectsSymlinkReplacement(t *testing.T) {
	hostRoot := t.TempDir()
	for _, name := range []string{"file", "target"} {
		if err := os.WriteFile(filepath.Join(hostRoot, name), []byte(name), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)
		path := decorFSProbePath(root, "/file")
		if _, err := fs.StatAt(ctx, runtime.SetupCreds, path, &vfs.StatOptions{}); err != nil {
			t.Fatal(err)
		}
		if err := os.Remove(filepath.Join(hostRoot, "file")); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink("target", filepath.Join(hostRoot, "file")); err != nil {
			t.Fatal(err)
		}
		stat, err := fs.StatAt(ctx, runtime.SetupCreds, path, &vfs.StatOptions{})
		if err != nil || stat.Mode&linux.FileTypeMask != linux.ModeSymlink {
			t.Fatalf("replacement symlink: %+v, %v", stat, err)
		}
		path.FollowFinalSymlink = true
		stat, err = fs.StatAt(ctx, runtime.SetupCreds, path, &vfs.StatOptions{})
		if err != nil || stat.Mode&linux.FileTypeMask != linux.ModeRegular || stat.Size != uint64(len("target")) {
			t.Fatalf("symlink target: %+v, %v", stat, err)
		}
	})
}

func TestDecorFSAppendTracksHostEndAndStatusFlags(t *testing.T) {
	hostRoot := t.TempDir()
	name := filepath.Join(hostRoot, "file")
	if err := os.WriteFile(name, []byte("prefix"), 0o600); err != nil {
		t.Fatal(err)
	}
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		root := decorFSProbeRoot(t, runtime)
		file, err := runtime.Kernel.VFS().OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(root, "/file"), &vfs.OpenOptions{Flags: linux.O_RDWR | linux.O_APPEND})
		if err != nil {
			t.Fatal(err)
		}
		defer file.DecRef(ctx)
		write := func(value string, wantOffset int64) {
			t.Helper()
			if n, err := file.Write(ctx, usermem.BytesIOSequence([]byte(value)), vfs.WriteOptions{}); err != nil || n != int64(len(value)) {
				t.Fatalf("write %q: n=%d err=%v", value, n, err)
			}
			if off, err := file.Seek(ctx, 0, linux.SEEK_CUR); err != nil || off != wantOffset {
				t.Fatalf("offset after %q: got %d want %d err=%v", value, off, wantOffset, err)
			}
		}
		write("A", 7)
		if n, err := file.PWrite(ctx, usermem.BytesIOSequence([]byte("B")), 0, vfs.WriteOptions{}); err != nil || n != 1 {
			t.Fatalf("append pwrite: n=%d err=%v", n, err)
		}
		if off, err := file.Seek(ctx, 0, linux.SEEK_CUR); err != nil || off != 7 {
			t.Fatalf("pwrite moved the file description offset: %d %v", off, err)
		}
		native, err := os.OpenFile(name, os.O_WRONLY|os.O_APPEND, 0)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := native.WriteString("C"); err != nil {
			t.Fatal(err)
		}
		if err := native.Close(); err != nil {
			t.Fatal(err)
		}
		write("D", 10)
		if err := file.SetStatusFlags(ctx, runtime.SetupCreds, linux.O_RDWR); err != nil {
			t.Fatal(err)
		}
		if _, err := file.Seek(ctx, 0, linux.SEEK_SET); err != nil {
			t.Fatal(err)
		}
		write("Z", 1)
		if err := file.SetStatusFlags(ctx, runtime.SetupCreds, linux.O_RDWR|linux.O_APPEND); err != nil {
			t.Fatal(err)
		}
		write("E", 11)
		if data, err := os.ReadFile(name); err != nil || string(data) != "ZrefixABCDE" {
			t.Fatalf("mixed append and positioned writes: %q %v", data, err)
		}
	})
}
