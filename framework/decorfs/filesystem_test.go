//go:build linux || android

package decorfs

import (
	"encoding/binary"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"testing"
	"unsafe"

	"golang.org/x/sys/unix"
)

// TestMain strips CAP_DAC_OVERRIDE and CAP_DAC_READ_SEARCH when running as UID 0
// (e.g. inside RBE containers) so mode-0000 DAC checks fail with EACCES as on
// non-root hosts while retaining UID 0 ownership of TEST_TMPDIR.
func TestMain(m *testing.M) {
	if os.Geteuid() == 0 {
		if err := dropDACCapabilities(); err != nil {
			fmt.Fprintf(os.Stderr, "decorfs TestMain: drop DAC capabilities: %v\n", err)
			os.Exit(1)
		}
	}
	os.Exit(m.Run())
}

func dropDACCapabilities() error {
	hdr := unix.CapUserHeader{Version: unix.LINUX_CAPABILITY_VERSION_3}
	var data [2]unix.CapUserData
	if err := unix.Capget(&hdr, &data[0]); err != nil {
		return err
	}
	const dacMask = (uint32(1) << unix.CAP_DAC_OVERRIDE) | (uint32(1) << unix.CAP_DAC_READ_SEARCH)
	if (data[0].Effective|data[0].Permitted)&dacMask == 0 {
		return nil
	}
	data[0].Effective &^= dacMask
	data[0].Permitted &^= dacMask
	_, _, errno := syscall.AllThreadsSyscall(
		unix.SYS_CAPSET,
		uintptr(unsafe.Pointer(&hdr)),
		uintptr(unsafe.Pointer(&data[0])),
		0,
	)
	if errno != 0 {
		return errno
	}
	return nil
}

func testCapValue() string {
	var raw [20]byte
	binary.LittleEndian.PutUint32(raw[:4], 0x02000000) // VFS_CAP_REVISION_2
	return string(raw[:])
}

type fixture struct {
	t       testing.TB
	dataDir string
	path    string
	fs      *Host
	root    *HostFile
}

func (f *fixture) open(t testing.TB, dataDir, path string) {
	t.Helper()
	f.t, f.dataDir, f.path = t, dataDir, path
	fs, err := OpenHost(dataDir)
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

// importRoot pins an already opened host FD and settles its bucket, as a mount
// root does through Resolve.
func (fs *Host) importRoot(fd int, readonly bool) (*HostFile, error) {
	f, err := fs.newFile(fd, readonly)
	if err != nil {
		return nil, err
	}
	unlock, err := fs.lockFiles(false, f)
	if err != nil {
		f.Close()
		return nil, err
	}
	unlock()
	return f, nil
}

func (f *fixture) lookup(name string) *HostFile {
	f.t.Helper()
	file, err := f.root.Lookup(name)
	if err != nil {
		f.t.Fatal(err)
	}
	result := file
	f.t.Cleanup(result.Close)
	return result
}

func (f *fixture) stat(file *HostFile) unix.Statx_t {
	f.t.Helper()
	var stat unix.Statx_t
	if err := file.Stat(file.FD(), &stat); err != nil {
		f.t.Fatal(err)
	}
	return stat
}

func (f *fixture) readDir(file *HostFile) ([]HostDirent, error) {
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
	if stat := b.stat(second); stat.Uid != 0 || stat.Gid != 0 {
		t.Fatalf("owner before first metadata write: uid=%d gid=%d", stat.Uid, stat.Gid)
	}
	if err := first.setOwner(42, 43); err != nil {
		t.Fatal(err)
	}
	value := strings.Repeat("x", xattrSizeMax)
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

func TestFsyncAfterPeerRewritesAttributes(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var a, b fixture
	a.open(t, data, path)
	b.open(t, data, path)
	writer, reader := a.lookup("file"), b.lookup("file")
	value := strings.Repeat("v", xattrSizeMax)
	if err := writer.SetXattr("user.shared", value, 0); err != nil {
		t.Fatal(err)
	}
	if _, err := reader.GetXattr("user.shared", 0); err != nil {
		t.Fatal(err)
	}
	table := b.fs.store.table(reader.id)
	previous := table.current().generation
	for range arenaHeadroom/xattrSizeMax + 1 {
		if err := writer.SetXattr("user.shared", value, 0); err != nil {
			t.Fatal(err)
		}
	}
	if table.state.generation(table.index) == previous {
		t.Fatal("attribute writes did not replace the table")
	}
	if err := reader.Sync(reader.FD(), false); err != nil {
		t.Fatal(err)
	}
	if m := table.current(); m.generation != table.state.generation(table.index) {
		t.Fatalf("fsync synced generation %d, current %d", m.generation, table.state.generation(table.index))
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
	value := testCapValue()
	for range 3 {
		if err := first.SetXattr(xattrSecurityCapability, value, 0); err != nil {
			t.Fatal(err)
		}
		if _, err := unix.Pwrite(fd, []byte("new"), 0); err != nil {
			t.Fatal(err)
		}
		// Data mutation clears the shared file capability before writing.
		if err := second.DropCapability(); err != nil {
			t.Fatal(err)
		}
		if _, err := first.GetXattr(xattrSecurityCapability, 0); err != unix.ENODATA {
			t.Fatalf("late capability survived: %v", err)
		}
	}
	if err := first.SetXattr(xattrSecurityCapability, value, 0); err != nil {
		t.Fatal(err)
	}
	truncated, err := second.Open(unix.O_WRONLY | unix.O_TRUNC)
	if err != nil {
		t.Fatal(err)
	}
	_ = unix.Close(truncated)
	if _, err := first.GetXattr(xattrSecurityCapability, 0); err != unix.ENODATA {
		t.Fatalf("truncate retained capability: %v", err)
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
	for _, f := range []*HostFile{a.root, b.root} {
		go func(file *HostFile) {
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

func TestPrivateFilesystemDirectoryIsHiddenFromDataDirMount(t *testing.T) {
	data := t.TempDir()
	if err := os.Mkdir(filepath.Join(data, "files"), 0o700); err != nil {
		t.Fatal(err)
	}
	var f fixture
	f.open(t, data, data)
	statePath := filepath.Join(data, "decorfs", "state")
	if state, err := os.Stat(statePath); err != nil || !state.Mode().IsRegular() {
		t.Fatalf("shared state at %s: %v %v", statePath, state, err)
	}
	f.lookup("files")
	if _, err := f.root.Lookup("decorfs"); err != unix.ENOENT {
		t.Fatalf("private directory lookup: %v", err)
	}
	entries, err := f.readDir(f.root)
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		if entry.Name == "decorfs" {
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
	mounted, err := f.fs.Resolve(filepath.Join(f.path, "b"), false)
	if err != nil {
		t.Fatal(err)
	}
	defer mounted.Close()
	row, found, err := f.fs.store.findLink(original.id)
	if err != nil || !found {
		t.Fatalf("missing managed object: %v", err)
	}
	if _, err := f.fs.Resolve(f.fs.body(row), false); err != unix.EACCES {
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

func (f *fixture) convert(original *HostFile, oldName, newName string) (*HostFile, error) {
	releaseConvert, err := f.fs.lockL2SConvert()
	if err != nil {
		return nil, err
	}
	defer releaseConvert()
	unlock, err := f.fs.lockFiles(true, f.root, original)
	if err != nil {
		return nil, err
	}
	defer unlock()
	origin := nameRef{parent: f.root, name: oldName}
	return f.root.convertLinkLocked(original, &origin, newName)
}
