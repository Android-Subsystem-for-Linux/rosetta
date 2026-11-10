//go:build linux || android

package appfs

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
)

func TestTemporaryPermissionRecoveryWithAndWithoutNames(t *testing.T) {
	for _, action := range []string{"dac", "directory-dac", "fd-dac"} {
		t.Run(action, func(t *testing.T) {
			c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
			if err := os.WriteFile(filepath.Join(c.path, "a"), []byte("original"), 0o600); err != nil {
				t.Fatal(err)
			}
			var owner fixture
			owner.open(t, c.data, c.path)
			original := owner.lookup("a")
			target := original
			if action == "directory-dac" {
				target = owner.root
			}
			if err := target.Chmod(0); err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _ = unix.Chmod(c.path, 0o700) })
			if action == "fd-dac" {
				if err := owner.root.Unlink("a", 0); err != nil {
					t.Fatal(err)
				}
				fd, err := unix.FcntlInt(uintptr(original.FD()), unix.F_DUPFD_CLOEXEC, 0)
				if err != nil {
					t.Fatal(err)
				}
				extra := os.NewFile(uintptr(fd), "original")
				defer func() { _ = extra.Close() }()
				c.extra = []*os.File{extra}
			}
			c.kill(action, operationDAC, "mode-added")
			var f fixture
			f.open(t, c.data, c.path)
			var file *hostFile
			if action == "fd-dac" {
				fd, err := unix.FcntlInt(uintptr(original.FD()), unix.F_DUPFD_CLOEXEC, 0)
				if err != nil {
					t.Fatal(err)
				}
				imported, err := f.fs.importRoot(fd, false)
				if err != nil {
					t.Fatal(err)
				}
				defer imported.Close()
				file = imported
			} else if action == "directory-dac" {
				file = f.root
			} else {
				file = f.lookup("a")
			}
			if stat := f.stat(file); stat.Mode&0o7777 != 0 {
				t.Fatalf("temporary permissions survived: %#o", stat.Mode)
			}
			if action == "directory-dac" {
				if err := f.root.Chmod(0o700); err != nil {
					t.Fatal(err)
				}
			}
			c.clean(&f)
		})
	}
}

func TestLiveInstanceRepairsBeforeLookupAndAncestorRename(t *testing.T) {
	for _, move := range []bool{false, true} {
		t.Run(strconv.FormatBool(move), func(t *testing.T) {
			data, root := t.TempDir(), t.TempDir()
			source := filepath.Join(root, "top", "child")
			if err := os.MkdirAll(source, 0o700); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(filepath.Join(source, "a"), []byte("original"), 0o600); err != nil {
				t.Fatal(err)
			}
			var live fixture
			live.open(t, data, root)
			c := crashCase{t: t, data: data, path: source}
			c.kill("convert", operationConvert, "target-alias-created")
			if move {
				if err := live.root.Rename("top", live.root, "moved", 0); err != nil {
					t.Fatal(err)
				}
				source = filepath.Join(root, "moved", "child")
			} else {
				top := live.lookup("top")
				child, err := top.Lookup("child")
				if err != nil {
					t.Fatal(err)
				}
				defer child.Close()
				a, err := child.Lookup("a")
				if err != nil {
					t.Fatal(err)
				}
				a.Close()
			}
			bytes, err := os.ReadFile(filepath.Join(source, "a"))
			if err != nil || string(bytes) != "original" {
				t.Fatalf("original unavailable after recovery: %q %v", bytes, err)
			}
			if _, err := os.Lstat(filepath.Join(source, "b")); !os.IsNotExist(err) {
				t.Fatalf("uncommitted alias retained: %v", err)
			}
			c.path = root
			c.clean(&live)
		})
	}
}

func TestOwnershipAndCapabilityCommitTogether(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := f.root.setOwner(42, 43); err != nil {
		t.Fatal(err)
	}
	if err := f.root.SetXattr("security.capability", "original-capability", 0); err != nil {
		t.Fatal(err)
	}
	if _, err := f.fs.store.db.Exec(`CREATE TRIGGER reject_capability BEFORE DELETE ON file_xattrs BEGIN SELECT RAISE(FAIL,'injected failure'); END`); err != nil {
		t.Fatal(err)
	}
	if err := f.root.setOwner(44, 45); err != unix.EIO {
		t.Fatalf("owner update should fail: %v", err)
	}
	if stat := f.stat(f.root); stat.Uid != 42 || stat.Gid != 43 {
		t.Fatalf("owner partially committed: %+v", stat)
	}
	if value, err := f.root.GetXattr("security.capability", 0); err != nil || value != "original-capability" {
		t.Fatalf("capability partially committed: %q %v", value, err)
	}
}

func TestReadonlyTruncateDoesNotRemoveCapability(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "a"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	original := f.lookup("a")
	if err := original.SetXattr("security.capability", "value", 0); err != nil {
		t.Fatal(err)
	}
	fd, err := unix.FcntlInt(uintptr(original.FD()), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	imported, err := f.fs.importRoot(fd, true)
	if err != nil {
		t.Fatal(err)
	}
	defer imported.Close()
	if fd, err := imported.Open(unix.O_WRONLY | unix.O_TRUNC); err != unix.EROFS {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		t.Fatalf("readonly truncate: %v", err)
	}
	if value, err := original.GetXattr("security.capability", 0); err != nil || value != "value" {
		t.Fatalf("readonly operation changed capability: %q %v", value, err)
	}
}

func TestSyncPropagatesNativeAndDatabaseFailures(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "a"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	original := f.lookup("a")
	if err := original.Sync(1<<29, false); err != unix.EBADF {
		t.Fatalf("native sync failure hidden: %v", err)
	}
	closed, err := f.fs.store.db.Conn(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if err := closed.Close(); err != nil {
		t.Fatal(err)
	}
	writer := f.fs.store.writer
	f.fs.store.writer = &writeConnection{conn: closed}
	defer func() { f.fs.store.writer = writer }()
	if err := original.Sync(-1, false); err != unix.EIO {
		t.Fatalf("metadata sync failure hidden: %v", err)
	}
}

func TestRecoveryPreservesUnexpectedDirectoryEntries(t *testing.T) {
	c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
	if err := os.WriteFile(filepath.Join(c.path, "a"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	var live fixture
	live.open(t, c.data, c.path)
	original := live.lookup("a")
	c.kill("convert", operationConvert, "body-moved")
	if err := os.WriteFile(filepath.Join(c.path, "a"), []byte("unrelated"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := live.root.Lookup("a"); err != unix.ESTALE {
		t.Fatalf("unexpected source was overwritten: %v", err)
	}
	value, err := os.ReadFile(filepath.Join(c.path, "a"))
	if err != nil || string(value) != "unrelated" {
		t.Fatalf("unrelated data damaged: %q %v", value, err)
	}
	pending, err := live.fs.store.operations()
	if err != nil || len(pending) != 1 {
		t.Fatalf("recovery evidence discarded: %d %v", len(pending), err)
	}
	if pending[0].Original != original.id {
		t.Fatal("recovery lost original identity")
	}
	if data, err := os.ReadFile(live.fs.body(pending[0].row())); err != nil || string(data) != "original" {
		t.Fatalf("original anchor damaged: %q %v", data, err)
	}
	// Remove only the test's injected bypass and let the same live instance recover.
	if err := os.Remove(filepath.Join(c.path, "a")); err != nil {
		t.Fatal(err)
	}
	restored := live.lookup("a")
	if restored.id != original.id {
		t.Fatal("original inode not restored")
	}
	c.clean(&live)
}

func TestMalformedRecoveryDoesNotFallBackToNativeLookup(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	location, err := f.root.operationName("new", nil)
	if err != nil {
		t.Fatal(err)
	}
	op := &operation{Kind: operationCreate, Target: location, Mode: unix.S_IFREG | 0o600}
	if err := op.start(f.fs, f.root); err != nil {
		t.Fatal(err)
	}
	if _, err := f.fs.store.db.Exec(`UPDATE file_operations SET payload=payload || ' trailing' WHERE operation_id=?`, op.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := f.root.Lookup("new"); err != unix.EIO {
		t.Fatalf("malformed record bypassed recovery: %v", err)
	}
	if err := f.fs.store.finishOperation(op.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := f.root.Lookup("new"); err != unix.ENOENT {
		t.Fatalf("normal lookup unavailable after removing test corruption: %v", err)
	}
}

func TestBusyIntentDoesNotStartNativeCreation(t *testing.T) {
	var f fixture
	data := t.TempDir()
	f.open(t, data, t.TempDir())
	if _, err := f.fs.store.writer.exec("PRAGMA busy_timeout=25"); err != nil {
		t.Fatal(err)
	}
	other, err := openStore(filepath.Join(data, "databases", "filesystem.db"), assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = other.close() }()
	connection, err := other.db.Conn(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = connection.Close() }()
	if _, err := connection.ExecContext(context.Background(), "BEGIN IMMEDIATE"); err != nil {
		t.Fatal(err)
	}
	defer func() { _, _ = connection.ExecContext(context.Background(), "ROLLBACK") }()
	file, fd, err := f.root.Create("new", unix.O_RDWR, 0o600, 42, 43)
	if file != nil || fd >= 0 || err != unix.EBUSY {
		t.Fatalf("busy creation: file=%v fd=%d err=%v", file, fd, err)
	}
	entries, err := os.ReadDir(f.path)
	if err != nil || len(entries) != 0 {
		t.Fatalf("native creation began without an intent: %v %v", entries, err)
	}
	pending, err := f.fs.store.operations()
	if err != nil || len(pending) != 0 {
		t.Fatalf("failed intent retained: %v %v", pending, err)
	}
	if _, err := connection.ExecContext(context.Background(), "ROLLBACK"); err != nil {
		t.Fatal(err)
	}
	file, fd, err = f.root.Create("new", unix.O_RDWR, 0o600, 42, 43)
	if err != nil {
		t.Fatal(err)
	}
	file.Close()
	_ = unix.Close(fd)
}

func TestDatabaseFullPreservesExistingAttributes(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := f.root.setOwner(42, 43); err != nil {
		t.Fatal(err)
	}
	if err := f.root.SetXattr("user.original", "kept", 0); err != nil {
		t.Fatal(err)
	}
	var pages int
	if err := f.fs.store.db.QueryRow("PRAGMA page_count").Scan(&pages); err != nil {
		t.Fatal(err)
	}
	if _, err := f.fs.store.writer.exec(fmt.Sprintf("PRAGMA max_page_count=%d", pages)); err != nil {
		t.Fatal(err)
	}
	if err := f.root.SetXattr("user.original", strings.Repeat("x", 65536), 0); err != unix.ENOSPC {
		t.Fatalf("database full not propagated: %v", err)
	}
	if value, err := f.root.GetXattr("user.original", 0); err != nil || value != "kept" {
		t.Fatalf("failed write changed xattr: %q %v", value, err)
	}
	if stat := f.stat(f.root); stat.Uid != 42 || stat.Gid != 43 {
		t.Fatalf("failed write damaged ownership: %+v", stat)
	}
	if _, err := f.fs.store.writer.exec("PRAGMA max_page_count=100000"); err != nil {
		t.Fatal(err)
	}
	if err := f.root.SetXattr("user.original", "replacement", 0); err != nil {
		t.Fatal(err)
	}
}

func TestPublishedBirthKeepsDecisionUntilCleanupSucceeds(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	injected := false
	f.fs.onStep = func(point string, op *operation) {
		if point == "published" && op.Kind == operationCreate && !injected {
			injected = true
			if _, err := f.fs.store.db.Exec(`CREATE TRIGGER reject_finish BEFORE DELETE ON file_operations BEGIN SELECT RAISE(FAIL,'injected cleanup failure'); END`); err != nil {
				t.Fatal(err)
			}
		}
	}
	file, fd, err := f.root.Create("new", unix.O_RDWR, 0o600, 42, 43)
	if file != nil || fd >= 0 || err != unix.EIO {
		t.Fatalf("cleanup failure hidden: %v %d %v", file, fd, err)
	}
	pending, err := f.fs.store.operations()
	if err != nil || len(pending) != 1 || !pending[0].Committed {
		t.Fatalf("committed decision lost: %v %v", pending, err)
	}
	if _, err := os.Stat(filepath.Join(f.path, "new")); err != nil {
		t.Fatalf("committed inode removed: %v", err)
	}
	if file, err := f.root.Lookup("new"); err != unix.EIO {
		if file != nil {
			file.Close()
		}
		t.Fatalf("unfinished recovery was bypassed: %v", err)
	}
	if _, err := f.fs.store.db.Exec("DROP TRIGGER reject_finish"); err != nil {
		t.Fatal(err)
	}
	restored := f.lookup("new")
	if stat := f.stat(restored); stat.Uid != 42 || stat.Gid != 43 {
		t.Fatalf("published attributes incomplete: %+v", stat)
	}
	c := crashCase{t: t, path: f.path}
	c.clean(&f)
}

func TestBirthRecoveryThroughUnsearchableAncestors(t *testing.T) {
	for _, point := range []string{"staged", "committed", "published"} {
		t.Run(point, func(t *testing.T) {
			c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
			ancestorPath := filepath.Join(c.path, "ancestor")
			if err := os.MkdirAll(filepath.Join(ancestorPath, "parent"), 0o700); err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() {
				if err := os.Chmod(ancestorPath, 0o700); err != nil {
					t.Error(err)
				}
			})
			c.kill("ancestor-create", operationCreate, point)
			var f fixture
			f.open(t, c.data, c.path)
			ancestor := f.lookup("ancestor")
			parentFile, err := ancestor.Lookup("parent")
			if err != nil {
				t.Fatal(err)
			}
			defer parentFile.Close()
			parent := parentFile
			child, err := parent.Lookup("new")
			if point == "staged" {
				if child != nil {
					child.Close()
				}
				if err != unix.ENOENT {
					t.Fatalf("uncommitted name exposed: %v", err)
				}
			} else {
				if err != nil {
					t.Fatal(err)
				}
				defer child.Close()
				stat := f.stat(child)
				if stat.Uid != 42 || stat.Gid != 43 || uint32(stat.Mode)&0o7777 != 0o400 {
					t.Fatalf("committed attributes incomplete: %+v", stat)
				}
			}
			if stat := f.stat(ancestor); uint32(stat.Mode)&0o7777 != 0 {
				t.Fatalf("ancestor mode not restored: %#o", stat.Mode)
			}
			entries, err := f.readDir(parent)
			if err != nil {
				t.Fatal(err)
			}
			expected := 1
			if point == "staged" {
				expected = 0
			}
			if len(entries) != expected {
				t.Fatalf("staged entries survived recovery: %+v", entries)
			}
			c.clean(&f)
		})
	}
}
