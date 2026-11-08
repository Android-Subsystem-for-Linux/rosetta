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
		writer *File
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
	backend := &hostFS{}
	if _, err := backend.open(data, assets.New()); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = backend.Close() }()
	fd, err := unix.Open(os.Getenv("APPFS_REVISION_ROOT"), unix.O_PATH|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	root, err := backend.importRoot(fd, false)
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
