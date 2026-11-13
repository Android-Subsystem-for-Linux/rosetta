//go:build linux || android

package appfs

import (
	"encoding/json"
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
	store.beginEpoch(operationsSlot)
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
	store.beginEpoch(store.metadataSlot(writer.root.id.bucket()))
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
			previous := before.beginEpoch(operationsSlot)
			if _, err := before.writer.exec(ending); err != nil {
				t.Fatal(err)
			}
			if _, err := after.writer.exec("BEGIN IMMEDIATE"); err != nil {
				t.Fatal(err)
			}
			after.beginEpoch(operationsSlot)
			if _, err := after.writer.exec(`INSERT INTO file_operations(operation_id,kind,committed,payload) VALUES('next',?,0,'{}')`, operationCreate); err != nil {
				t.Fatal(err)
			}
			before.finishEpoch(previous)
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

func TestMetadataCacheIsPerBucket(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)

	var first, second *hostFile
	var secondName string
	for i := 0; i < 64 && second == nil; i++ {
		name := "file-" + strconv.Itoa(i)
		if err := os.WriteFile(filepath.Join(path, name), nil, 0o600); err != nil {
			t.Fatal(err)
		}
		file := reader.lookup(name)
		if first == nil {
			first = file
			continue
		}
		if file.id.bucket() != first.id.bucket() {
			second, secondName = file, name
		}
	}
	if second == nil {
		t.Fatal("could not find inodes in two buckets")
	}
	if stat := reader.stat(first); stat.Uid != 0 {
		t.Fatalf("first owner: %d", stat.Uid)
	}
	if stat := reader.stat(second); stat.Uid != 0 {
		t.Fatalf("second owner: %d", stat.Uid)
	}

	store := reader.fs.store
	firstBucket, secondBucket := first.id.bucket(), second.id.bucket()
	firstEpoch, secondEpoch := store.bucketEpoch(firstBucket), store.bucketEpoch(secondBucket)
	if _, err := writer.lookup(secondName).SetStat(&linux.Statx{Mask: linux.STATX_UID, UID: 42}, false); err != nil {
		t.Fatal(err)
	}
	if got := store.bucketEpoch(firstBucket); got != firstEpoch {
		t.Fatalf("unrelated bucket epoch changed: %d -> %d", firstEpoch, got)
	}
	if got := store.bucketEpoch(secondBucket); got == secondEpoch {
		t.Fatalf("changed bucket epoch not published: %d", got)
	}
	store.metadata[firstBucket].mu.Lock()
	cached, ok := store.metadata[firstBucket].attributes[first.id]
	store.metadata[firstBucket].mu.Unlock()
	if !ok || cached.revision != firstEpoch {
		t.Fatalf("unrelated commit invalidated cached attributes: ok=%t entry=%+v", ok, cached)
	}
	if stat := reader.stat(first); stat.Uid != 0 {
		t.Fatalf("first owner changed: %d", stat.Uid)
	}
	if stat := reader.stat(second); stat.Uid != 42 {
		t.Fatalf("second owner not refreshed: %d", stat.Uid)
	}
}

func TestMetadataCommitKeepsOperationCache(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	store := reader.fs.store
	if pending, err := store.hasOperations(); err != nil || pending {
		t.Fatalf("initial operations: pending=%t err=%v", pending, err)
	}
	epoch := store.opsEpochCache.Load()
	if _, err := writer.lookup("file").SetStat(&linux.Statx{Mask: linux.STATX_UID, UID: 43}, false); err != nil {
		t.Fatal(err)
	}
	if got := store.opsEpochCache.Load(); got != epoch {
		t.Fatalf("metadata commit republished operations: %d -> %d", epoch, got)
	}
	if pending, err := store.hasOperations(); err != nil || pending {
		t.Fatalf("operations after metadata commit: pending=%t err=%v", pending, err)
	}
}

func TestWritesPublishOnlyTouchedSlots(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "source"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var writer fixture
	writer.open(t, data, path)
	source := writer.lookup("source")
	store := writer.fs.store
	bucket := source.id.bucket()

	metadataBefore, operationsBefore := store.bucketEpoch(bucket), store.opsEpoch()
	if _, err := source.SetStat(&linux.Statx{Mask: linux.STATX_UID, UID: 44}, false); err != nil {
		t.Fatal(err)
	}
	if got := store.bucketEpoch(bucket); got == metadataBefore {
		t.Fatal("chown did not publish metadata")
	}
	if got := store.opsEpoch(); got != operationsBefore {
		t.Fatalf("chown published operations: %d -> %d", operationsBefore, got)
	}

	metadataBefore, operationsBefore = store.bucketEpoch(bucket), store.opsEpoch()
	if err := source.SetXattr("user.test", "value", 0); err != nil {
		t.Fatal(err)
	}
	if got := store.bucketEpoch(bucket); got == metadataBefore {
		t.Fatal("xattr did not publish metadata")
	}
	if got := store.opsEpoch(); got != operationsBefore {
		t.Fatalf("xattr published operations: %d -> %d", operationsBefore, got)
	}

	metadataBefore, operationsBefore = store.bucketEpoch(bucket), store.opsEpoch()
	alias, err := writer.root.Link(source, "alias")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	if got := store.bucketEpoch(bucket); got == metadataBefore {
		t.Fatal("link did not publish metadata")
	}
	if got := store.opsEpoch(); got == operationsBefore {
		t.Fatal("link did not publish operations")
	}
}

func TestOpenQueriesOperationsInsteadOfAssumingEmpty(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var writer fixture
	writer.open(t, data, path)
	store := writer.fs.store
	pendingOp, err := json.Marshal(&operation{
		Kind:   operationCreate,
		Target: operationName{Path: path, Parent: writer.root.id, Name: "pending"},
		Mode:   uint32(linux.S_IFREG | 0o600),
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := store.writer.exec("BEGIN IMMEDIATE"); err != nil {
		t.Fatal(err)
	}
	token := store.beginEpoch(operationsSlot)
	if _, err := store.writer.exec(`INSERT INTO file_operations(operation_id,kind,committed,payload) VALUES('stale',?,0,?)`, operationCreate, string(pendingOp)); err != nil {
		t.Fatal(err)
	}
	if _, err := store.writer.exec(`INSERT INTO file_operation_scopes(operation_id,host_dev,host_ino) VALUES(?,?,?)`, "stale", int64(writer.root.id.dev), int64(writer.root.id.ino)); err != nil {
		t.Fatal(err)
	}
	if _, err := store.writer.exec("COMMIT"); err != nil {
		t.Fatal(err)
	}
	store.finishEpoch(token)
	t.Cleanup(func() {
		_, _ = store.writer.exec(`DELETE FROM file_operations WHERE operation_id='stale'`)
	})

	reopened, err := openStore(filepath.Join(data, "databases", "filesystem.db"), assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := reopened.close(); err != nil {
			t.Error(err)
		}
	}()
	if pending, err := reopened.hasOperations(); err != nil || !pending {
		t.Fatalf("reopened store assumed an empty operations table: pending=%t err=%v", pending, err)
	}
}
