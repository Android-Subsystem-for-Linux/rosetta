//go:build linux || android

package appfs

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

type fixture struct {
	t       testing.TB
	dataDir string
	path    string
	fs      *hostState
	root    *hostFile
}

func (f *fixture) open(t testing.TB, dataDir, path string) {
	t.Helper()
	f.t, f.dataDir, f.path = t, dataDir, path
	fs, err := openHostState(dataDir, assets.New())
	if err != nil {
		t.Fatal(err)
	}
	f.fs = fs
	fd, err := unix.Open(path, unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	root, err := fs.importRoot(fd, false)
	if err != nil {
		t.Fatal(err)
	}
	f.root = root
	t.Cleanup(func() {
		f.root.Close()
		if err := fs.Close(); err != nil {
			t.Error(err)
		}
	})
}

func (f *fixture) lookup(name string) *hostFile {
	f.t.Helper()
	file, err := f.root.Lookup(name)
	if err != nil {
		f.t.Fatal(err)
	}
	result := file
	f.t.Cleanup(result.Close)
	return result
}

func (f *fixture) stat(file *hostFile) unix.Statx_t {
	f.t.Helper()
	var stat unix.Statx_t
	if err := file.Stat(file.FD(), &stat); err != nil {
		f.t.Fatal(err)
	}
	return stat
}

func (f *fixture) readDir(file *hostFile) ([]hostDirent, error) {
	f.t.Helper()
	fd, err := file.Open(unix.O_RDONLY | unix.O_DIRECTORY)
	if err != nil {
		return nil, err
	}
	defer func() { _ = unix.Close(fd) }()
	return file.ReadDir(fd)
}

func TestAttributesFollowInodeAcrossInstancesAndRestart(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "file"), []byte("original"), 0o644); err != nil {
		t.Fatal(err)
	}
	var a, b fixture
	a.open(t, data, path)
	b.open(t, data, path)
	first, second := a.lookup("file"), b.lookup("file")
	if err := first.setOwner(42, 43); err != nil {
		t.Fatal(err)
	}
	value := strings.Repeat("x", linux.XATTR_SIZE_MAX)
	if err := first.SetXattr("user.shared", value, unix.XATTR_CREATE); err != nil {
		t.Fatal(err)
	}
	if stat := b.stat(second); stat.Uid != 42 || stat.Gid != 43 {
		t.Fatalf("other instance ownership: %+v", stat)
	}
	if got, err := second.GetXattr("user.shared", 0); err != nil || got != value {
		t.Fatalf("other instance xattr: len=%d err=%v", len(got), err)
	}
	// A single-column chown must preserve the other instance's latest column.
	if err := second.setOwner(^uint32(0), 44); err != nil {
		t.Fatal(err)
	}
	if err := first.setOwner(45, ^uint32(0)); err != nil {
		t.Fatal(err)
	}
	if stat := b.stat(second); stat.Uid != 45 || stat.Gid != 44 {
		t.Fatalf("single-field update overwrote another field: %+v", stat)
	}
	first.Close()
	second.Close()
	a.root.Close()
	b.root.Close()
	if err := a.fs.Close(); err != nil {
		t.Fatal(err)
	}
	if err := b.fs.Close(); err != nil {
		t.Fatal(err)
	}
	var restarted fixture
	restarted.open(t, data, path)
	file := restarted.lookup("file")
	if stat := restarted.stat(file); stat.Uid != 45 || stat.Gid != 44 {
		t.Fatalf("restart lost ownership: %+v", stat)
	}
	if got, err := file.GetXattr("user.shared", 0); err != nil || got != value {
		t.Fatalf("restart lost xattr: len=%d err=%v", len(got), err)
	}
	if err := restarted.root.Unlink("file", 0); err != nil {
		t.Fatal(err)
	}
	if stat := restarted.stat(file); stat.Nlink != 0 || stat.Uid != 45 {
		t.Fatalf("unlinked original inode: %+v", stat)
	}
	if got, err := file.GetXattr("user.shared", 0); err != nil || got != value {
		t.Fatalf("unlink lost open inode attributes: len=%d err=%v", len(got), err)
	}
}

func TestLateCapabilitySetIsClearedThroughPreviouslyOpenedFile(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "file"), []byte("old"), 0o600); err != nil {
		t.Fatal(err)
	}
	var a, b fixture
	a.open(t, data, path)
	b.open(t, data, path)
	first, second := a.lookup("file"), b.lookup("file")
	fd, err := second.Open(unix.O_RDWR)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	if err := second.DropCapability(); err != nil {
		t.Fatal(err)
	}
	value := (&linux.VfsCapData{MagicEtc: linux.VFS_CAP_REVISION_2}).ToString()
	for range 3 {
		if err := first.SetXattr(linux.XATTR_SECURITY_CAPABILITY, value, 0); err != nil {
			t.Fatal(err)
		}
		if _, err := unix.Pwrite(fd, []byte("new"), 0); err != nil {
			t.Fatal(err)
		}
		// Data mutation clears the shared file capability before writing.
		if err := second.DropCapability(); err != nil {
			t.Fatal(err)
		}
		if _, err := first.GetXattr(linux.XATTR_SECURITY_CAPABILITY, 0); err != unix.ENODATA {
			t.Fatalf("late capability survived: %v", err)
		}
	}
	if err := first.SetXattr(linux.XATTR_SECURITY_CAPABILITY, value, 0); err != nil {
		t.Fatal(err)
	}
	truncated, err := second.Open(unix.O_WRONLY | unix.O_TRUNC)
	if err != nil {
		t.Fatal(err)
	}
	_ = unix.Close(truncated)
	if _, err := first.GetXattr(linux.XATTR_SECURITY_CAPABILITY, 0); err != unix.ENODATA {
		t.Fatalf("truncate retained capability: %v", err)
	}
}

func TestAbsentCapabilityDoesNotAcquireDatabaseWriter(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	conn, err := f.fs.store.db.Conn(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = conn.Close() }()
	if _, err := conn.ExecContext(context.Background(), "BEGIN IMMEDIATE"); err != nil {
		t.Fatal(err)
	}
	defer func() { _, _ = conn.ExecContext(context.Background(), "ROLLBACK") }()
	result := make(chan error, 1)
	go func() { result <- f.root.DropCapability() }()
	select {
	case err := <-result:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(time.Second):
		t.Fatal("absent capability waited for SQLite writer")
	}
}

func TestExclusiveXattrCreationAcrossInstances(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var a, b fixture
	a.open(t, data, path)
	b.open(t, data, path)
	var start sync.WaitGroup
	start.Add(1)
	results := make(chan error, 2)
	for _, f := range []*hostFile{a.root, b.root} {
		go func(file *hostFile) {
			start.Wait()
			results <- file.SetXattr("user.race", "value", unix.XATTR_CREATE)
		}(f)
	}
	start.Done()
	x, y := <-results, <-results
	if !((x == nil && errors.Is(y, unix.EEXIST)) || (y == nil && errors.Is(x, unix.EEXIST))) {
		t.Fatalf("exclusive creation: %v, %v", x, y)
	}
}

func TestDatabaseFailureReturnsConcreteErrnoAndPreservesOldValue(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := f.root.SetXattr("user.original", "kept", 0); err != nil {
		t.Fatal(err)
	}
	if _, err := f.fs.store.db.Exec(`CREATE TRIGGER reject_attributes BEFORE INSERT ON file_xattrs BEGIN SELECT RAISE(FAIL,'injected failure'); END`); err != nil {
		t.Fatal(err)
	}
	err := f.root.SetXattr("user.original", "replacement", 0)
	if errno, ok := err.(unix.Errno); !ok || errno != unix.EIO {
		t.Fatalf("non-native errno at VFS boundary: %T %v", err, err)
	}
	if got, err := f.root.GetXattr("user.original", 0); err != nil || got != "kept" {
		t.Fatalf("failed update changed old value: %q %v", got, err)
	}
	if err := f.fs.failure(unix.EACCES, unix.EROFS); err != unix.EACCES {
		t.Fatalf("joined cleanup error: %T %v", err, err)
	}
}

func TestRealChmodAndTemporaryDAC(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "file"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	file := f.lookup("file")
	if err := file.Chmod(0); err != nil {
		t.Fatal(err)
	}
	fd, err := file.Open(unix.O_RDWR)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := unix.Pwrite(fd, []byte("changed"), 0); err != nil {
		t.Fatal(err)
	}
	_ = unix.Close(fd)
	if stat := f.stat(file); stat.Mode&0o7777 != 0 {
		t.Fatalf("temporary file permissions retained: %#o", stat.Mode)
	}
	if err := f.root.Chmod(0); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = unix.Chmod(f.path, 0o700) })
	child, fd, err := f.root.Create("child", unix.O_RDWR, 0o400, 0, 0)
	if err != nil {
		t.Fatal(err)
	}
	child.Close()
	_ = unix.Close(fd)
	if stat := f.stat(f.root); stat.Mode&0o7777 != 0 {
		t.Fatalf("temporary directory permissions retained: %#o", stat.Mode)
	}
}

func TestPrivateLinkDirectoryIsHiddenFromItsParent(t *testing.T) {
	data := t.TempDir()
	var f fixture
	f.open(t, data, data)
	files := f.lookup("files")
	if _, err := files.Lookup("l2s"); err != unix.ENOENT {
		t.Fatalf("private directory lookup: %v", err)
	}
	entries, err := f.readDir(files)
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		if entry.Name == "l2s" {
			t.Fatalf("private directory listed: %+v", entries)
		}
	}
}

func TestManagedLinksPreserveOriginalInodeAndOpenAttributes(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "a"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	original := f.lookup("a")
	if err := original.SetXattr("user.link", "shared", 0); err != nil {
		t.Fatal(err)
	}
	// Force conversion independently of this process's SELinux hardlink
	// policy. App-domain native denial is also exercised by the test ELF.
	alias, err := f.convert(original, "a", "b")
	if err != nil {
		t.Fatal(err)
	}
	defer alias.Close()
	mounted, err := f.fs.ResolveMount(filepath.Join(f.path, "b"), false)
	if err != nil {
		t.Fatal(err)
	}
	defer mounted.Close()
	row, found, err := f.fs.store.findLink(original.id)
	if err != nil || !found {
		t.Fatalf("missing managed object: %v", err)
	}
	if _, err := f.fs.ResolveMount(f.fs.body(row), false); err != unix.EACCES {
		t.Fatalf("private backing path exported: %v", err)
	}
	if stat := f.stat(mounted); stat.Ino != original.id.ino || stat.Nlink != 2 {
		t.Fatalf("bind root lost managed identity: %+v", stat)
	}
	if stat := f.stat(alias); stat.Ino != original.id.ino || stat.Nlink != 2 || stat.Mode&unix.S_IFMT != unix.S_IFREG {
		t.Fatalf("managed alias identity: %+v", stat)
	}
	if err := f.root.Rename("b", f.root, "c", unix.RENAME_NOREPLACE); err != nil {
		t.Fatal(err)
	}
	if err := f.root.Unlink("a", 0); err != nil {
		t.Fatal(err)
	}
	remaining := f.lookup("c")
	if stat := f.stat(remaining); stat.Nlink != 1 {
		t.Fatalf("remaining count: %+v", stat)
	}
	if err := f.root.Unlink("c", 0); err != nil {
		t.Fatal(err)
	}
	if stat := f.stat(original); stat.Nlink != 0 {
		t.Fatalf("anchor retained: %+v", stat)
	}
	importFD, err := unix.FcntlInt(uintptr(original.FD()), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	imported, err := f.fs.importRoot(importFD, false)
	if err != nil {
		t.Fatalf("deleted original FD import: %v", err)
	}
	defer imported.Close()
	if got, err := imported.GetXattr("user.link", 0); err != nil || got != "shared" {
		t.Fatalf("imported inode lost attributes: %q %v", got, err)
	}
	if got, err := original.GetXattr("user.link", 0); err != nil || got != "shared" {
		t.Fatalf("original open inode lost attributes: %q %v", got, err)
	}
}

func (f *fixture) convert(original *hostFile, oldName, newName string) (*hostFile, error) {
	origin := nameRef{parent: f.root, name: oldName}
	dest := nameRef{parent: f.root, name: newName}
	unlock, err := f.fs.lockNames(true, false, []*hostFile{original}, &origin, &dest)
	if err != nil {
		return nil, err
	}
	defer unlock()
	if dest.file != nil {
		return nil, unix.EEXIST
	}
	return f.root.convertLinkLocked(original, &origin, newName)
}
