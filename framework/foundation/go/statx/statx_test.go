//go:build linux || android

package statx

import (
	"os"
	"path/filepath"
	"runtime"
	"testing"

	"golang.org/x/sys/unix"
)

func TestHostStatxDescriptorCompatibility(t *testing.T) {
	t.Logf("GOOS=%s statx_allowed=%t", runtime.GOOS, statxAllowed)
	root := t.TempDir()
	path := filepath.Join(root, "file")
	data := []byte("immutable descriptor identity")
	if err := os.WriteFile(path, data, 0o640); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(root, "link")
	if err := os.Symlink("file", link); err != nil {
		t.Fatal(err)
	}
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
			defer func() { _ = unix.Close(fd) }()
			var got unix.Statx_t
			if err := Statx(fd, "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS|unix.STATX_BTIME, &got); err != nil {
				t.Fatal(err)
			}
			if got.Mask&unix.STATX_BASIC_STATS != unix.STATX_BASIC_STATS || int(got.Mode)&unix.S_IFMT != item.kind {
				t.Fatalf("invalid mask/type: %+v", got)
			}
			var expected unix.Stat_t
			if err := unix.Fstatat(fd, "", &expected, unix.AT_EMPTY_PATH); err != nil {
				t.Fatal(err)
			}
			if got.Ino != expected.Ino || got.Size != uint64(expected.Size) || got.Mode != uint16(expected.Mode) || got.Uid != expected.Uid || got.Gid != expected.Gid {
				t.Fatalf("descriptor metadata mismatch: %+v vs %+v", got, expected)
			}
			if !statxAllowed && (got.Mask&unix.STATX_BTIME != 0 || got.Btime.Sec != 0 || got.Btime.Nsec != 0) {
				t.Fatal("birth time fabricated")
			}
			// Always exercise the fstatat fallback directly to verify it matches
			// and never fabricates birth time.
			var fallback unix.Statx_t
			if err := statxFromStat(fd, "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS|unix.STATX_BTIME, &fallback); err != nil {
				t.Fatal(err)
			}
			if fallback.Mask != unix.STATX_BASIC_STATS || fallback.Btime.Sec != 0 || fallback.Btime.Nsec != 0 {
				t.Fatalf("fallback fabricated birth time or unexpected mask: %+v", fallback)
			}
			if fallback.Ino != expected.Ino || fallback.Size != uint64(expected.Size) || fallback.Mode != uint16(expected.Mode) ||
				unix.Mkdev(fallback.Dev_major, fallback.Dev_minor) != expected.Dev {
				t.Fatalf("fallback metadata mismatch: %+v vs %+v", fallback, expected)
			}
		})
	}
	fd, err := unix.Open(path, unix.O_PATH|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	var before, after unix.Statx_t
	if err := Statx(fd, "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS, &before); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := Statx(fd, "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS, &after); err != nil || after.Ino != before.Ino || after.Size != uint64(len(data)) || after.Nlink != 0 {
		t.Fatalf("unlinked identity: %+v %v", after, err)
	}
	if err := Statx(-1, "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS, &after); err != unix.EBADF {
		t.Fatalf("bad fd: %v", err)
	}
	if err := Statx(fd, "", unix.AT_EMPTY_PATH, int(unix.STATX__RESERVED), &after); err != unix.EINVAL {
		t.Fatalf("reserved mask: %v", err)
	}
	if err := statxFromStat(fd, "", unix.AT_EMPTY_PATH, int(unix.STATX__RESERVED), &after); err != unix.EINVAL {
		t.Fatalf("fallback reserved mask: %v", err)
	}
	if err := statxFromStat(fd, "", unix.AT_EMPTY_PATH|unix.AT_STATX_FORCE_SYNC|unix.AT_STATX_DONT_SYNC, unix.STATX_BASIC_STATS, &after); err != unix.EINVAL {
		t.Fatalf("fallback conflicting sync flags: %v", err)
	}
	if err := statxFromStat(fd, "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS, nil); err != unix.EFAULT {
		t.Fatalf("fallback nil result: %v", err)
	}
}

func TestStatxFallbackHandlesRelativeLookups(t *testing.T) {
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "file"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("file", filepath.Join(root, "link")); err != nil {
		t.Fatal(err)
	}
	dir, err := unix.Open(root, unix.O_PATH|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(dir) }()
	for _, item := range []struct {
		name  string
		flags int
		kind  int
	}{
		{"file", unix.AT_SYMLINK_NOFOLLOW | unix.AT_NO_AUTOMOUNT, unix.S_IFREG},
		{"link", unix.AT_SYMLINK_NOFOLLOW | unix.AT_NO_AUTOMOUNT, unix.S_IFLNK},
		{"link", 0, unix.S_IFREG},
	} {
		var got unix.Statx_t
		if err := statxFromStat(dir, item.name, item.flags, unix.STATX_BASIC_STATS|unix.STATX_BTIME, &got); err != nil {
			t.Fatalf("%s/%#x: %v", item.name, item.flags, err)
		}
		if int(got.Mode)&unix.S_IFMT != item.kind || got.Mask != unix.STATX_BASIC_STATS || got.Btime.Sec != 0 || got.Btime.Nsec != 0 {
			t.Fatalf("%s/%#x: %+v", item.name, item.flags, got)
		}
	}
	var got unix.Statx_t
	if err := statxFromStat(dir, "missing", unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &got); err != unix.ENOENT {
		t.Fatalf("missing child: %v", err)
	}
}
