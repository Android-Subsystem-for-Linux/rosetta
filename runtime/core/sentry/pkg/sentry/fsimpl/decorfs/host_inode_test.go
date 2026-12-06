//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"testing"

	"golang.org/x/sys/unix"
)

func TestInodeReleaseClosesTheOwningHostReference(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	path := filepath.Join(f.path, "file")
	if err := os.WriteFile(path, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	file := f.lookup("file")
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
