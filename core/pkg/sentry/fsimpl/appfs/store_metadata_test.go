//go:build linux || android

package appfs

import (
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

func TestMetadataCacheSeesLocalAndExternalOwnershipCommits(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	first, second := reader.lookup("file"), writer.lookup("file")
	if stat := reader.stat(first); stat.Uid != 0 {
		t.Fatalf("initial owner: %d", stat.Uid)
	}
	for _, change := range []struct {
		name   string
		writer *hostFile
		uid    uint32
	}{
		{"external-positive", second, 42},
		{"local-positive", first, 43},
		{"external-default", second, 0},
		{"local-positive-after-default", first, 44},
	} {
		_, err := change.writer.SetStat(&linux.Statx{Mask: linux.STATX_UID, UID: change.uid}, false)
		if err != nil {
			t.Fatal(err)
		}
		if stat := reader.stat(first); stat.Uid != change.uid {
			t.Fatalf("%s: owner=%d want=%d", change.name, stat.Uid, change.uid)
		}
	}
}

func TestMetadataCacheRechecksAnInterruptedCommitPublication(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	store := writer.fs.store
	if _, err := store.writer.exec("BEGIN IMMEDIATE"); err != nil {
		t.Fatal(err)
	}
	if _, err := store.writer.exec(`INSERT INTO file_operations(operation_id,kind,committed,payload) VALUES('interrupted',?,0,'{}')`, operationCreate); err != nil {
		t.Fatal(err)
	}
	store.beginRevision()
	if pending, err := reader.fs.store.hasOperations(); err != nil || pending {
		t.Fatalf("uncommitted record was visible: pending=%t err=%v", pending, err)
	}
	if _, err := store.writer.exec("COMMIT"); err != nil {
		t.Fatal(err)
	}
	// Leave the publication marker as it was immediately before COMMIT,
	// as when a writer exits before publishing completion.
	if pending, err := reader.fs.store.hasOperations(); err != nil || !pending {
		t.Fatalf("committed recovery record was hidden: pending=%t err=%v", pending, err)
	}
	if _, err := store.writer.exec("DELETE FROM file_operations"); err != nil {
		t.Fatal(err)
	}
}

func TestCapabilityAbsenceRechecksAnInterruptedCommitPublication(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	if err := reader.root.DropCapability(); err != nil {
		t.Fatal(err)
	}
	store := writer.fs.store
	if _, err := store.writer.exec("BEGIN IMMEDIATE"); err != nil {
		t.Fatal(err)
	}
	store.beginRevision()
	if _, err := store.writer.exec(`INSERT INTO file_xattrs(host_dev,host_ino,name,value) VALUES(?,?,?,?)`,
		int64(writer.root.id.dev), int64(writer.root.id.ino), linux.XATTR_SECURITY_CAPABILITY, []byte("capability")); err != nil {
		t.Fatal(err)
	}
	if err := reader.root.DropCapability(); err != nil {
		t.Fatal(err)
	}
	if _, err := store.writer.exec("COMMIT"); err != nil {
		t.Fatal(err)
	}
	if err := reader.root.DropCapability(); err != nil {
		t.Fatal(err)
	}
	if _, err := writer.root.GetXattr(linux.XATTR_SECURITY_CAPABILITY, 0); err != unix.ENODATA {
		t.Fatalf("capability survived interrupted publication: %v", err)
	}
}

func TestOlderWriterCannotPublishTheNextTransaction(t *testing.T) {
	for _, ending := range []string{"COMMIT", "ROLLBACK"} {
		t.Run(ending, func(t *testing.T) {
			data, path := t.TempDir(), t.TempDir()
			var reader, first, second fixture
			reader.open(t, data, path)
			first.open(t, data, path)
			second.open(t, data, path)
			before, after := first.fs.store, second.fs.store
			if _, err := before.writer.exec("BEGIN IMMEDIATE"); err != nil {
				t.Fatal(err)
			}
			previous := before.beginRevision()
			if _, err := before.writer.exec(ending); err != nil {
				t.Fatal(err)
			}
			if _, err := after.writer.exec("BEGIN IMMEDIATE"); err != nil {
				t.Fatal(err)
			}
			after.beginRevision()
			if _, err := after.writer.exec(`INSERT INTO file_operations(operation_id,kind,committed,payload) VALUES('next',?,0,'{}')`, operationCreate); err != nil {
				t.Fatal(err)
			}
			before.finishRevision(previous)
			if pending, err := reader.fs.store.hasOperations(); err != nil || pending {
				t.Fatalf("uncommitted record visible: pending=%t err=%v", pending, err)
			}
			if _, err := after.writer.exec("COMMIT"); err != nil {
				t.Fatal(err)
			}
			if pending, err := reader.fs.store.hasOperations(); err != nil || !pending {
				t.Fatalf("previous publisher hid the next commit: pending=%t err=%v", pending, err)
			}
			if err := after.finishOperation("next"); err != nil {
				t.Fatal(err)
			}
		})
	}
}

func TestMetadataCacheKeepsLinkCountsSharedAndHostSizeFresh(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	first, second := reader.lookup("file"), writer.lookup("file")
	if stat := reader.stat(first); stat.Nlink != 1 || stat.Size != 0 {
		t.Fatalf("initial stat: %+v", stat)
	}
	alias, err := writer.root.Link(second, "alias")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	if stat := reader.stat(first); stat.Nlink != 2 {
		t.Fatalf("new alias not observed: %d", stat.Nlink)
	}
	if err := writer.root.Unlink("alias", 0); err != nil {
		t.Fatal(err)
	}
	fd, err := second.Open(unix.O_WRONLY)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	if n, err := unix.Pwrite(fd, []byte("changed"), 0); err != nil || n != 7 {
		t.Fatalf("host write: n=%d err=%v", n, err)
	}
	if stat := reader.stat(first); stat.Nlink != 1 || stat.Size != 7 {
		t.Fatalf("updated stat: %+v", stat)
	}
}

func TestMetadataCacheDoesNotHideAnotherProcessRecoveryRecord(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "a"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	var reader fixture
	reader.open(t, data, path)
	original := reader.lookup("a")
	if stat := reader.stat(original); stat.Nlink != 1 {
		t.Fatalf("initial link count: %d", stat.Nlink)
	}
	crash := crashCase{t: t, data: data, path: path}
	crash.kill("convert", operationConvert, "target-alias-created")
	if stat := reader.stat(original); stat.Nlink != 1 {
		t.Fatalf("recovered link count: %d", stat.Nlink)
	}
	if bytes, err := os.ReadFile(filepath.Join(path, "a")); err != nil || string(bytes) != "original" {
		t.Fatalf("original after recovery: %q %v", bytes, err)
	}
	if _, err := os.Lstat(filepath.Join(path, "b")); !os.IsNotExist(err) {
		t.Fatalf("uncommitted alias retained: %v", err)
	}
	crash.clean(&reader)
}

// TestRevisionSubprocess commits an owner change from a separate process; the
// parent below must observe it through the shared revision mapping alone.
func TestRevisionSubprocess(t *testing.T) {
	data := os.Getenv("APPFS_REVISION_DATA")
	if data == "" {
		return
	}
	host := &hostState{}
	if _, err := host.open(data, assets.New()); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = host.Close() }()
	fd, err := unix.Open(os.Getenv("APPFS_REVISION_ROOT"), unix.O_PATH|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	root, err := host.importRoot(fd, false)
	if err != nil {
		t.Fatal(err)
	}
	defer root.Close()
	uid, err := strconv.Atoi(os.Getenv("APPFS_REVISION_UID"))
	if err != nil {
		t.Fatal(err)
	}
	file, err := root.Lookup("file")
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	if _, err := file.SetStat(&linux.Statx{Mask: linux.STATX_UID, UID: uint32(uid)}, false); err != nil {
		t.Fatal(err)
	}
}

func TestMetadataCacheSeesACommitFromAnotherProcess(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var reader fixture
	reader.open(t, data, path)
	file := reader.lookup("file")
	if stat := reader.stat(file); stat.Uid != 0 {
		t.Fatalf("initial owner: %d", stat.Uid)
	}
	command := exec.Command(os.Args[0], "-test.run=^TestRevisionSubprocess$")
	command.Env = append(os.Environ(),
		"APPFS_REVISION_DATA="+data, "APPFS_REVISION_ROOT="+path, "APPFS_REVISION_UID=77")
	if output, err := command.CombinedOutput(); err != nil {
		t.Fatalf("child commit: %v\n%s", err, output)
	}
	if stat := reader.stat(file); stat.Uid != 77 {
		t.Fatalf("owner after external commit: %d", stat.Uid)
	}
}
