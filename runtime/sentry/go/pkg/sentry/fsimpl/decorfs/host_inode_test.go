//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"testing"

	hostdecorfs "github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
)

func TestInodeReleaseClosesTheOwningHostReference(t *testing.T) {
	host, err := hostdecorfs.OpenHost(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := host.Close(); err != nil {
			t.Error(err)
		}
	})
	dir := t.TempDir()
	root, err := host.Resolve(dir, false)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(root.Close)
	path := filepath.Join(dir, "file")
	if err := os.WriteFile(path, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	file, err := root.Lookup("file")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(file.Close)
	inode := hostInode{file: file}
	inode.inode.init(&inode)
	inode.closeHostFDs()
	if fd := file.FD(); fd != -1 {
		t.Fatalf("released inode retained a stale host descriptor: %d", fd)
	}
	fd, err := unix.Open(path, unix.O_RDONLY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	file.Close()
	inode.closeHostFDs()
	if _, err := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0); err != nil {
		t.Fatalf("repeated cleanup closed a reused descriptor %d: %v", fd, err)
	}
}
