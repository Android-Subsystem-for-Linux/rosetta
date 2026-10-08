//go:build android

package cache

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/AndroidGoLab/ndk/sharedmem"
	"golang.org/x/sys/unix"
)

func TestASharedMemoryPendingAndDiskFetch(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	s := f.open("container")
	fd := sharedmem.ASharedMemory_create("cache-test", 4096)
	if fd < 0 {
		t.Fatal("NDK shared memory creation failed")
	}
	file := os.NewFile(uintptr(fd), "cache-test")
	defer func() { _ = file.Close() }()
	view, err := unix.Mmap(int(fd), 0, 4096, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	copy(view[7:], "payload")
	if err := unix.Munmap(view); err != nil {
		t.Fatal(err)
	}
	if sharedmem.ASharedMemory_setProt(fd, unix.PROT_READ) != 0 {
		t.Fatal("NDK read-only protection failed")
	}
	tx, err := s.db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback() }()
	status, err := s.Publish([]Publication{{"group", "object", 7, 7}, {"group", "empty", 0, 0}}, file)
	if err != nil || len(status) != 2 || status[0] != 0 || status[1] != 0 {
		t.Fatalf("NDK publish=(%v,%v)", status, err)
	}
	for _, disk := range []bool{false, true} {
		if disk {
			if err := tx.Rollback(); err != nil {
				t.Fatal(err)
			}
			f.rows(s, 2)
		}
		reply, err := s.Fetch([]Query{{0, "group", "object"}, {0, "group", "empty"}})
		if err != nil {
			t.Fatal(err)
		}
		if reply.Results[0] != (Result{0, 1}) || reply.Results[1] != (Result{0, 1}) ||
			reply.Entries[0].Length != 7 || reply.Entries[1].Length != 0 ||
			f.read(reply, 0) != "payload" || f.read(reply, 1) != "" {
			reply.Close()
			t.Fatalf("NDK fetch ranges/content mismatch, disk=%v", disk)
		}
		item := reply.Entries[0]
		target := reply.Files[item.FD]
		info, err := target.Stat()
		if err != nil || disk && !info.Mode().IsRegular() {
			reply.Close()
			t.Fatalf("disk Fetch did not return a regular file: %v", err)
		}
		writable, err := unix.Mmap(int(target.Fd()), 0, 4096, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
		if err == nil {
			_ = unix.Munmap(writable)
			reply.Close()
			t.Fatalf("Fetch permits a writable shared mapping, disk=%v", disk)
		}
		reply.Close()
	}
}
