//go:build android && arm64

package gofer

import (
	"errors"
	"os"
	"path/filepath"
	"testing"

	"golang.org/x/sys/unix"
)

func TestHostFstatDescriptorSemantics(t *testing.T) {
	root := t.TempDir()
	path := filepath.Join(root, "file")
	if err := os.WriteFile(path, []byte("immutable descriptor view"), 0640); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(root, "link")
	if err := os.Symlink("file", link); err != nil {
		t.Fatal(err)
	}
	w := &Worker{}
	for _, item := range []struct {
		name, path  string
		flags, kind int
	}{
		{"file", path, unix.O_RDONLY, unix.S_IFREG},
		{"directory", root, unix.O_RDONLY | unix.O_DIRECTORY, unix.S_IFDIR},
		{"opath-file", path, unix.O_PATH, unix.S_IFREG},
		{"opath-symlink", link, unix.O_PATH | unix.O_NOFOLLOW, unix.S_IFLNK},
	} {
		t.Run(item.name, func(t *testing.T) {
			fd, err := unix.Open(item.path, item.flags|unix.O_CLOEXEC, 0)
			if err != nil {
				t.Fatal(err)
			}
			defer unix.Close(fd)
			got, err := w.hostStat(fd)
			if err != nil {
				t.Fatal(err)
			}
			if got.Mask != unix.STATX_BASIC_STATS || int(got.Mode)&unix.S_IFMT != item.kind {
				t.Fatalf("invalid field mask/type: %+v", got)
			}
			if got.Btime.Sec != 0 || got.Btime.Nsec != 0 {
				t.Fatal("birth time fabricated")
			}
			// Independent host statx is the oracle when the test host permits it.
			var reference unix.Statx_t
			if err = unix.Statx(fd, "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS, &reference); errors.Is(err, unix.ENOSYS) {
				t.Log("host kernel has no statx; descriptor semantics still checked")
				return
			} else if err != nil {
				t.Fatal(err)
			}
			if got.Ino != reference.Ino || got.Mode != reference.Mode || got.Nlink != reference.Nlink ||
				got.UID != reference.Uid || got.GID != reference.Gid || got.Size != reference.Size ||
				got.Blocks != reference.Blocks || got.Blksize != reference.Blksize ||
				got.DevMajor != reference.Dev_major || got.DevMinor != reference.Dev_minor ||
				got.RdevMajor != reference.Rdev_major || got.RdevMinor != reference.Rdev_minor ||
				got.Atime.Sec != reference.Atime.Sec || got.Atime.Nsec != reference.Atime.Nsec ||
				got.Mtime.Sec != reference.Mtime.Sec || got.Mtime.Nsec != reference.Mtime.Nsec ||
				got.Ctime.Sec != reference.Ctime.Sec || got.Ctime.Nsec != reference.Ctime.Nsec {
				t.Fatalf("fstat metadata differs from independent statx: got=%+v reference=%+v", got, reference)
			}
		})
	}
	fd, err := unix.Open(path, unix.O_RDONLY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer unix.Close(fd)
	before, err := w.hostStat(fd)
	if err != nil {
		t.Fatal(err)
	}
	if err = os.Remove(path); err != nil {
		t.Fatal(err)
	}
	after, err := w.hostStat(fd)
	if err != nil || after.Ino != before.Ino || after.Nlink != 0 || after.Size != before.Size {
		t.Fatalf("unlinked FD metadata lost: %+v %v", after, err)
	}
	if _, err = w.hostStat(-1); !errors.Is(err, unix.EBADF) {
		t.Fatalf("bad FD error: %v", err)
	}
}
