//go:build linux || android

package filebackend

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
)

// The child dies at an actual native/SQL boundary. No Go defer or compensation
// runs; the next independent backend must repair the persisted operation.
func TestRecoverySubprocess(t *testing.T) {
	action := os.Getenv("FILEBACKEND_RECOVERY_ACTION")
	if action == "" {
		return
	}
	kind, err := strconv.Atoi(os.Getenv("FILEBACKEND_RECOVERY_KIND"))
	if err != nil {
		t.Fatal(err)
	}
	hook := func(point string, op *operation) {
		if op.Kind == kind && point == os.Getenv("FILEBACKEND_RECOVERY_POINT") {
			if err := unix.Kill(os.Getpid(), unix.SIGKILL); err != nil {
				t.Fatal(err)
			}
			os.Exit(99)
		}
	}
	backend := &Backend{onStep: hook}
	if _, err := backend.open(os.Getenv("FILEBACKEND_RECOVERY_DATA"), assets.New()); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = backend.Close() }()
	fd, err := unix.Open(os.Getenv("FILEBACKEND_RECOVERY_ROOT"), unix.O_PATH|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	root, err := backend.Root(fd, false)
	if err != nil {
		t.Fatal(err)
	}
	defer root.Close()
	parent := root.(*File)
	switch action {
	case "create", "ancestor-create":
		if action == "ancestor-create" {
			ancestor, err := parent.Lookup("ancestor")
			if err != nil {
				t.Fatal(err)
			}
			defer ancestor.Close()
			nested, err := ancestor.Lookup("parent")
			if err != nil {
				t.Fatal(err)
			}
			defer nested.Close()
			if err := ancestor.Chmod(0); err != nil {
				t.Fatal(err)
			}
			parent = nested.(*File)
		}
		file, dataFD, err := parent.Create("new", unix.O_RDWR, 0o400, 42, 43)
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
		_ = unix.Close(dataFD)
	case "directory":
		file, err := parent.Mkdir("new", 0o400, 42, 43)
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "symlink":
		file, err := parent.Symlink("new", "original-target", 42, 43)
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "convert":
		original, err := parent.Lookup("a")
		if err != nil {
			t.Fatal(err)
		}
		defer original.Close()
		from := nameRef{parent: parent, name: "a"}
		to := nameRef{parent: parent, name: "b"}
		unlock, err := backend.lockNames(true, false, []*File{original.(*File)}, &from, &to)
		if err != nil {
			t.Fatal(err)
		}
		defer unlock()
		file, err := parent.convertLinkLocked(original.(*File), &from, "b")
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "add":
		original, err := parent.Lookup("a")
		if err != nil {
			t.Fatal(err)
		}
		defer original.Close()
		to := nameRef{parent: parent, name: "c"}
		unlock, err := backend.lockNames(true, false, []*File{original.(*File)}, &to)
		if err != nil {
			t.Fatal(err)
		}
		defer unlock()
		row, found, err := backend.store.findLink(original.(*File).id)
		if err != nil || !found {
			t.Fatalf("missing object: %v", err)
		}
		file, err := parent.linkAliasLocked(row, "c")
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "unlink":
		if err := parent.Unlink("b", 0); err != nil {
			t.Fatal(err)
		}
	case "rename":
		if err := parent.Rename("replacement", parent, "b", 0); err != nil {
			t.Fatal(err)
		}
	case "replace":
		if err := parent.Replace("b", []byte("new-complete-content"), 0o640, 42, 43); err != nil {
			t.Fatal(err)
		}
	case "dac":
		original, err := parent.Lookup("a")
		if err != nil {
			t.Fatal(err)
		}
		defer original.Close()
		dataFD, err := original.Open(unix.O_RDONLY)
		if err != nil {
			t.Fatal(err)
		}
		_ = unix.Close(dataFD)
	case "directory-dac":
		file, err := parent.Lookup("a")
		if err != nil {
			t.Fatal(err)
		}
		file.Close()
	case "fd-dac":
		original, err := backend.Root(3, false)
		if err != nil {
			t.Fatal(err)
		}
		defer original.Close()
		dataFD, err := original.Open(unix.O_RDONLY)
		if err != nil {
			t.Fatal(err)
		}
		_ = unix.Close(dataFD)
	case "recover":
		if err := backend.recover(nil); err != nil {
			t.Fatal(err)
		}
	default:
		t.Fatalf("unknown action %q", action)
	}
	t.Fatalf("checkpoint was not reached: %s/%d/%s", action, kind, os.Getenv("FILEBACKEND_RECOVERY_POINT"))
}

type crashCase struct {
	t     *testing.T
	data  string
	path  string
	extra []*os.File
}

func (c *crashCase) kill(action string, kind int, point string) {
	c.t.Helper()
	command := exec.Command(os.Args[0], "-test.run=^TestRecoverySubprocess$", "-test.v")
	command.Env = append(os.Environ(), "FILEBACKEND_RECOVERY_ACTION="+action, "FILEBACKEND_RECOVERY_KIND="+strconv.Itoa(kind), "FILEBACKEND_RECOVERY_POINT="+point, "FILEBACKEND_RECOVERY_DATA="+c.data, "FILEBACKEND_RECOVERY_ROOT="+c.path)
	command.ExtraFiles = c.extra
	output, err := command.CombinedOutput()
	exit, ok := err.(*exec.ExitError)
	if !ok {
		c.t.Fatalf("child did not die: %v\n%s", err, output)
	}
	status, ok := exit.Sys().(syscall.WaitStatus)
	if !ok || !status.Signaled() || status.Signal() != syscall.SIGKILL {
		c.t.Fatalf("child failed instead of reaching checkpoint: %v\n%s", err, output)
	}
}

func (c *crashCase) clean(f *fixture) {
	c.t.Helper()
	pending, err := f.fs.store.operations()
	if err != nil || len(pending) != 0 {
		c.t.Fatalf("remaining operations: %d %v", len(pending), err)
	}
	var scopes int
	if err := f.fs.store.db.QueryRow(`SELECT COUNT(*) FROM file_operation_scopes`).Scan(&scopes); err != nil || scopes != 0 {
		c.t.Fatalf("remaining scopes: %d %v", scopes, err)
	}
	names, err := os.ReadDir(c.path)
	if err != nil {
		c.t.Fatal(err)
	}
	for _, name := range names {
		if strings.HasPrefix(name.Name(), ".filebackend-") {
			c.t.Fatalf("staging entry retained: %s", name.Name())
		}
	}
}

func TestBirthRecoveryAtEveryPublicationBoundary(t *testing.T) {
	for _, action := range []string{"create", "directory", "symlink"} {
		for _, point := range []string{"prepared", "stage-created", "staged", "committed", "published", "finished"} {
			t.Run(action+"/"+point, func(t *testing.T) {
				c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
				c.kill(action, operationCreate, point)
				var f fixture
				f.open(t, c.data, c.path)
				file, err := f.root.Lookup("new")
				committed := point == "committed" || point == "published" || point == "finished"
				if !committed {
					if err != unix.ENOENT {
						if file != nil {
							file.Close()
						}
						t.Fatalf("uncommitted inode published: %v", err)
					}
				} else {
					if err != nil {
						t.Fatal(err)
					}
					defer file.Close()
					stat := f.stat(file.(*File))
					if stat.Uid != 42 || stat.Gid != 43 {
						t.Fatalf("incomplete ownership: %+v", stat)
					}
					if action == "symlink" {
						value, err := file.Readlink()
						if err != nil || value != "original-target" {
							t.Fatalf("symlink target: %q %v", value, err)
						}
					} else if stat.Mode&0o7777 != 0o400 {
						t.Fatalf("incomplete mode: %#o", stat.Mode)
					}
				}
				c.clean(&f)
			})
		}
	}
}

func TestConversionRecoveryAndRepeatedRecovery(t *testing.T) {
	for _, point := range []string{"prepared", "body-moved", "source-alias-created", "target-alias-created", "committed"} {
		for _, again := range []string{"", "recovering", "recovered"} {
			if point == "committed" && again != "" {
				continue
			}
			t.Run(point+"/"+again, func(t *testing.T) {
				c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
				if err := os.WriteFile(filepath.Join(c.path, "a"), []byte("original"), 0o600); err != nil {
					t.Fatal(err)
				}
				var owner fixture
				owner.open(t, c.data, c.path)
				original := owner.lookup("a")
				if err := original.SetXattr("user.kept", "value", 0); err != nil {
					t.Fatal(err)
				}
				c.kill("convert", operationConvert, point)
				if again != "" {
					c.kill("recover", operationConvert, again)
				}
				var f fixture
				f.open(t, c.data, c.path)
				a := f.lookup("a")
				if a.id != original.id {
					t.Fatal("original inode replaced")
				}
				b, err := f.root.Lookup("b")
				if point == "committed" {
					if err != nil {
						t.Fatal(err)
					}
					defer b.Close()
					if b.(*File).id != a.id || f.stat(a).Nlink != 2 {
						t.Fatal("committed aliases disagree")
					}
				} else if err != unix.ENOENT {
					if b != nil {
						b.Close()
					}
					t.Fatalf("uncommitted alias retained: %v", err)
				}
				if value, err := a.GetXattr("user.kept", 0); err != nil || value != "value" {
					t.Fatalf("attributes lost: %q %v", value, err)
				}
				c.clean(&f)
			})
		}
	}
}

func TestCountedNameRecovery(t *testing.T) {
	cases := []struct {
		action string
		kind   int
		point  string
		last   bool
	}{
		{"add", operationAdd, "alias-created", false}, {"add", operationAdd, "committed", false},
		{"unlink", operationRemove, "name-removed", false}, {"unlink", operationRemove, "committed", false},
		{"unlink", operationRemove, "name-removed", true}, {"unlink", operationRemove, "committed", true}, {"unlink", operationRemove, "body-removed", true},
		{"rename", operationRename, "name-replaced", false}, {"rename", operationRename, "committed", false},
		{"rename", operationRename, "name-replaced", true}, {"rename", operationRename, "committed", true}, {"rename", operationRename, "body-removed", true},
		{"replace", operationCreate, "staged", false}, {"replace", operationCreate, "committed", false}, {"replace", operationCreate, "published", false},
		{"replace", operationCreate, "staged", true}, {"replace", operationCreate, "committed", true}, {"replace", operationCreate, "published", true},
	}
	for _, item := range cases {
		t.Run(fmt.Sprintf("%s/%s/last=%t", item.action, item.point, item.last), func(t *testing.T) {
			c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
			if err := os.WriteFile(filepath.Join(c.path, "a"), []byte("original"), 0o600); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(filepath.Join(c.path, "replacement"), []byte("replacement"), 0o600); err != nil {
				t.Fatal(err)
			}
			var owner fixture
			owner.open(t, c.data, c.path)
			original := owner.lookup("a")
			replacement := owner.lookup("replacement")
			if err := original.SetXattr("user.kept", "value", 0); err != nil {
				t.Fatal(err)
			}
			alias, err := owner.convert(original, "a", "b")
			if err != nil {
				t.Fatal(err)
			}
			alias.Close()
			if item.last {
				if err := owner.root.Unlink("a", 0); err != nil {
					t.Fatal(err)
				}
			}
			c.kill(item.action, item.kind, item.point)
			var f fixture
			f.open(t, c.data, c.path)
			committed := item.point == "committed" || item.point == "body-removed" || item.point == "published"
			count := uint32(2)
			if item.last {
				count = 1
			}
			switch item.action {
			case "add":
				extra, err := f.root.Lookup("c")
				if committed {
					if err != nil {
						t.Fatal(err)
					}
					extra.Close()
					count++
				} else if err != unix.ENOENT {
					t.Fatalf("failed add retained: %v", err)
				}
			case "unlink":
				b, err := f.root.Lookup("b")
				if committed {
					if err != unix.ENOENT {
						if b != nil {
							b.Close()
						}
						t.Fatalf("committed deletion restored: %v", err)
					}
					count--
				} else {
					if err != nil {
						t.Fatal(err)
					}
					b.Close()
				}
			case "rename":
				b := f.lookup("b")
				if committed {
					if b.id != replacement.id {
						t.Fatal("replacement identity lost")
					}
					if _, err := f.root.Lookup("replacement"); err != unix.ENOENT {
						t.Fatalf("source retained after rename: %v", err)
					}
					count--
				} else if b.id != original.id || f.lookup("replacement").id != replacement.id {
					t.Fatal("rollback did not restore both names")
				}
			case "replace":
				b := f.lookup("b")
				if committed {
					if b.id == original.id {
						t.Fatal("replacement reused old inode")
					}
					if stat := f.stat(b); stat.Uid != 42 || stat.Gid != 43 || stat.Mode&0o7777 != 0o640 {
						t.Fatalf("replacement attributes: %+v", stat)
					}
					data, err := os.ReadFile(filepath.Join(c.path, "b"))
					if err != nil || string(data) != "new-complete-content" {
						t.Fatalf("partial replacement: %q %v", data, err)
					}
					count--
				} else if b.id != original.id {
					t.Fatal("uncommitted replacement published")
				}
			}
			if stat := owner.stat(original); stat.Nlink != count {
				t.Fatalf("open inode count: got %d want %d", stat.Nlink, count)
			}
			if value, err := original.GetXattr("user.kept", 0); err != nil || value != "value" {
				t.Fatalf("open inode attributes lost: %q %v", value, err)
			}
			c.clean(&f)
		})
	}
}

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
			var file *File
			if action == "fd-dac" {
				fd, err := unix.FcntlInt(uintptr(original.FD()), unix.F_DUPFD_CLOEXEC, 0)
				if err != nil {
					t.Fatal(err)
				}
				imported, err := f.fs.Root(fd, false)
				if err != nil {
					t.Fatal(err)
				}
				defer imported.Close()
				file = imported.(*File)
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
	imported, err := f.fs.Root(fd, true)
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
	if err := f.fs.store.db.Close(); err != nil {
		t.Fatal(err)
	}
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
	f.fs.store.db.SetMaxOpenConns(1)
	if _, err := f.fs.store.db.Exec("PRAGMA busy_timeout=25"); err != nil {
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
	f.fs.store.db.SetMaxOpenConns(1)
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
	if _, err := f.fs.store.db.Exec(fmt.Sprintf("PRAGMA max_page_count=%d", pages)); err != nil {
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
	if _, err := f.fs.store.db.Exec("PRAGMA max_page_count=100000"); err != nil {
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
			parent := parentFile.(*File)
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
				stat := f.stat(child.(*File))
				if stat.Uid != 42 || stat.Gid != 43 || uint32(stat.Mode)&0o7777 != 0o400 {
					t.Fatalf("committed attributes incomplete: %+v", stat)
				}
			}
			if stat := f.stat(ancestor); uint32(stat.Mode)&0o7777 != 0 {
				t.Fatalf("ancestor mode not restored: %#o", stat.Mode)
			}
			entries, err := parent.ReadDir()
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
