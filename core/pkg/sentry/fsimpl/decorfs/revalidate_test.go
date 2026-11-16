//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func (f *fixture) revalidate(name string, cached *hostFile) unix.Statx_t {
	f.t.Helper()
	var stat unix.Statx_t
	if err := f.root.revalidateChild(name, cached, &stat); err != nil {
		f.t.Fatal(err)
	}
	return stat
}

func TestRevalidationObservesSharedAttributesAndNameReplacement(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	name := filepath.Join(path, "file")
	if err := os.WriteFile(name, []byte("old"), 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	cached, original := reader.lookup("file"), writer.lookup("file")
	if stat := reader.revalidate("file", nil); stat.Ino != original.id.ino || stat.Size != 3 {
		t.Fatalf("uncached name: %+v", stat)
	}
	if err := original.setOwner(42, 43); err != nil {
		t.Fatal(err)
	}
	if err := original.Chmod(0o640); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(name, []byte("changed"), 0o600); err != nil {
		t.Fatal(err)
	}
	if stat := reader.revalidate("file", cached); stat.Ino != cached.id.ino || stat.Size != 7 ||
		stat.Uid != 42 || stat.Gid != 43 || stat.Mode&0o777 != 0o640 {
		t.Fatalf("shared attributes: %+v", stat)
	}
	if err := os.Rename(name, filepath.Join(path, "held")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(name, []byte("replacement"), 0o600); err != nil {
		t.Fatal(err)
	}
	var native unix.Stat_t
	if err := unix.Stat(name, &native); err != nil {
		t.Fatal(err)
	}
	if stat := reader.revalidate("file", cached); stat.Ino != native.Ino || stat.Ino == cached.id.ino {
		t.Fatalf("replacement identity: got %+v, native ino=%d, cached=%+v", stat, native.Ino, cached.id)
	}
	if stat := reader.stat(cached); stat.Ino != original.id.ino || stat.Uid != 42 || stat.Size != 7 {
		t.Fatalf("held inode changed with its former name: %+v", stat)
	}
	if err := os.Remove(name); err != nil {
		t.Fatal(err)
	}
	var stat unix.Statx_t
	if err := reader.root.revalidateChild("file", cached, &stat); err != unix.ENOENT {
		t.Fatalf("removed name: %v", err)
	}
}

func TestRevalidationResolvesManagedAliasesAndGuestSymlinks(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "source"), []byte("contents"), 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	cached, original := reader.lookup("source"), writer.lookup("source")
	if err := original.setOwner(42, 43); err != nil {
		t.Fatal(err)
	}
	alias, err := writer.convert(original, "source", "alias")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	for _, name := range []string{"source", "alias"} {
		if stat := reader.revalidate(name, cached); stat.Ino != original.id.ino || stat.Nlink != 2 ||
			uint32(stat.Mode)&unix.S_IFMT != unix.S_IFREG || stat.Uid != 42 || stat.Gid != 43 {
			t.Fatalf("converted name %q: %+v", name, stat)
		}
	}
	alias = reader.lookup("alias")
	if stat := reader.revalidate("alias", alias); stat.Ino != original.id.ino || stat.Nlink != 2 {
		t.Fatalf("cached alias: %+v", stat)
	}
	if err := os.Symlink("source", filepath.Join(path, "symlink")); err != nil {
		t.Fatal(err)
	}
	// fscrypt before Linux 5.15 reports the encrypted target length as st_size.
	var native unix.Stat_t
	if err := unix.Lstat(filepath.Join(path, "symlink"), &native); err != nil {
		t.Fatal(err)
	}
	symlink := reader.lookup("symlink")
	if stat := reader.revalidate("symlink", symlink); stat.Ino != symlink.id.ino ||
		uint32(stat.Mode)&unix.S_IFMT != unix.S_IFLNK || stat.Size != uint64(native.Size) {
		t.Fatalf("guest symlink followed as a managed alias: %+v", stat)
	}
	alias, err = writer.convert(writer.lookup("symlink"), "symlink", "symlink-alias")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	for _, name := range []string{"symlink", "symlink-alias"} {
		if stat := reader.revalidate(name, symlink); stat.Ino != symlink.id.ino || stat.Nlink != 2 ||
			uint32(stat.Mode)&unix.S_IFMT != unix.S_IFLNK || stat.Size != uint64(native.Size) {
			t.Fatalf("managed guest symlink %q: %+v", name, stat)
		}
	}
}

func TestRevalidationDetectsReplacedManagedAlias(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	for _, name := range []string{"original", "replacement"} {
		if err := os.WriteFile(filepath.Join(f.path, name), nil, 0o600); err != nil {
			t.Fatal(err)
		}
		alias, err := f.convert(f.lookup(name), name, name+"-alias")
		if err != nil {
			t.Fatal(err)
		}
		alias.Close()
	}
	cached := f.lookup("original-alias")
	replacement := f.lookup("replacement-alias")
	if err := cached.setOwner(42, 43); err != nil {
		t.Fatal(err)
	}
	if err := replacement.setOwner(44, 45); err != nil {
		t.Fatal(err)
	}
	if err := f.root.Rename("replacement-alias", f.root, "original-alias", 0); err != nil {
		t.Fatal(err)
	}
	if stat := f.revalidate("original-alias", cached); stat.Ino != replacement.id.ino || stat.Ino == cached.id.ino {
		t.Fatalf("alias replacement identity: %+v", stat)
	}
	if stat := f.stat(cached); stat.Nlink != 1 || stat.Uid != 42 || stat.Gid != 43 {
		t.Fatalf("original alias inode: %+v", stat)
	}
	if stat := f.stat(f.lookup("original-alias")); stat.Nlink != 2 || stat.Uid != 44 || stat.Gid != 45 {
		t.Fatalf("replacement alias inode: %+v", stat)
	}
}

func TestRevalidationRestoresDirectoryPermissions(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	cached := f.lookup("file")
	t.Cleanup(func() {
		if err := os.Chmod(f.path, 0o700); err != nil {
			t.Error(err)
		}
	})
	if err := f.root.Chmod(0); err != nil {
		t.Fatal(err)
	}
	if stat := f.revalidate("file", cached); stat.Ino != cached.id.ino || stat.Mode&0o777 != 0o600 {
		t.Fatalf("child under restricted parent: %+v", stat)
	}
	if stat := f.stat(f.root); stat.Mode&0o777 != 0 {
		t.Fatalf("parent permissions not restored: %#o", stat.Mode)
	}
}

func TestRevalidationWaitsForChildAttributes(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	name := filepath.Join(path, "file")
	if err := os.WriteFile(name, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	cached, original := reader.lookup("file"), writer.lookup("file")
	unlock, err := writer.fs.lockFiles(true, original)
	if err != nil {
		t.Fatal(err)
	}
	locked := true
	defer func() {
		if locked {
			unlock()
		}
	}()
	if err := os.Chmod(name, 0o400); err != nil {
		t.Fatal(err)
	}
	var observed unix.Statx_t
	done := make(chan error, 1)
	go func() { done <- reader.root.revalidateChild("file", cached, &observed) }()
	select {
	case err := <-done:
		t.Fatalf("revalidation bypassed the child lease: %v, stat=%+v", err, observed)
	case <-time.After(100 * time.Millisecond):
	}
	if err := os.Chmod(name, 0o600); err != nil {
		t.Fatal(err)
	}
	unlock()
	locked = false
	select {
	case err := <-done:
		if err != nil || observed.Mode&0o777 != 0o600 {
			t.Fatalf("temporary child mode leaked: %v, stat=%+v", err, observed)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("revalidation did not finish after child lease release")
	}
}

func TestRevalidationRecoversIncompleteConversion(t *testing.T) {
	c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
	if err := os.WriteFile(filepath.Join(c.path, "a"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	var f fixture
	f.open(t, c.data, c.path)
	cached := f.lookup("a")
	c.kill("convert", operationConvert, "body-moved")
	// The body already moved, so recovery completes the conversion instead of
	// undoing it: the source name becomes an alias of the same inode.
	if stat := f.revalidate("a", cached); stat.Ino != cached.id.ino || stat.Nlink != 2 || stat.Size != 8 {
		t.Fatalf("revalidation did not complete the conversion: %+v", stat)
	}
	c.clean(&f)
}
