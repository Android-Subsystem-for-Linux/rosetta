//go:build linux || android

package appfs

import (
	"fmt"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func TestGlobalLinksAcrossImportedDirectories(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	subdir := filepath.Join(path, "sub")
	if err := os.Mkdir(subdir, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(path, "original"), []byte("shared inode"), 0o600); err != nil {
		t.Fatal(err)
	}
	nativeCreated := true
	if err := os.Link(filepath.Join(path, "original"), filepath.Join(subdir, "native")); err != nil {
		if !os.IsPermission(err) {
			t.Fatal(err)
		}
		nativeCreated = false
		t.Log("host rejects native hardlinks; exercising the same cross-import names through l2s")
	}
	var a, b fixture
	a.open(t, data, path)
	b.open(t, data, subdir)
	original := a.lookup("original")
	if !nativeCreated {
		fd, err := unix.FcntlInt(uintptr(original.FD()), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			t.Fatal(err)
		}
		imported, err := b.fs.importRoot(fd, false)
		if err != nil {
			t.Fatal(err)
		}
		defer imported.Close()
		linked, err := b.root.Link(imported, "native")
		if err != nil {
			t.Fatal(err)
		}
		linked.Close()
	}
	native := b.lookup("native")
	if original.id != native.id {
		t.Fatal("native link changed inode")
	}
	var alias *hostFile
	var err error
	if nativeCreated {
		alias, err = a.convert(original, "original", "alias")
	} else {
		alias, err = a.root.Link(original, "alias")
	}
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	if stat := b.stat(native); stat.Nlink != 3 {
		t.Fatalf("native/simulated link count: %d", stat.Nlink)
	}
	if err := native.SetXattr("user.global", "shared", 0); err != nil {
		t.Fatal(err)
	}
	fd, err := unix.FcntlInt(uintptr(b.root.FD()), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	dest, err := a.fs.importRoot(fd, false)
	if err != nil {
		t.Fatal(err)
	}
	defer dest.Close()
	if err := a.root.Rename("alias", dest, "moved", 0); err != nil {
		t.Fatal(err)
	}
	moved := b.lookup("moved")
	if moved.id != original.id {
		t.Fatal("cross-import rename changed inode")
	}
	if got, err := moved.GetXattr("user.global", 0); err != nil || got != "shared" {
		t.Fatalf("shared attributes: %q %v", got, err)
	}
	fd, err = original.Open(unix.O_RDWR)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	mapping, err := unix.Mmap(fd, 0, 12, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Munmap(mapping) }()
	row, found, err := a.fs.store.findLink(original.id)
	if err != nil || !found {
		t.Fatalf("count row: %v %v", found, err)
	}
	body := a.fs.body(row)
	if err := a.root.Unlink("original", 0); err != nil {
		t.Fatal(err)
	}
	if err := b.root.Unlink("moved", 0); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Lstat(body); os.IsNotExist(err) == native.alias {
		t.Fatalf("backing lifetime disagrees with remaining name (alias=%v): %v", native.alias, err)
	}
	if _, found, err := b.fs.store.findLink(original.id); err != nil || found != native.alias {
		t.Fatalf("remaining name and row disagree: %v %v", found, err)
	}
	if stat := a.stat(original); stat.Nlink != 1 {
		t.Fatalf("real hardlink lost: %d", stat.Nlink)
	}
	if err := b.root.Unlink("native", 0); err != nil {
		t.Fatal(err)
	}
	if stat := a.stat(original); stat.Nlink != 0 {
		t.Fatalf("all names removed: %d", stat.Nlink)
	}
	if _, err := os.Lstat(body); !os.IsNotExist(err) {
		t.Fatalf("all names removed but body remains: %v", err)
	}
	if _, found, err := b.fs.store.findLink(original.id); err != nil || found {
		t.Fatalf("all names removed but row remains: %v %v", found, err)
	}
	copy(mapping, "still mapped")
	var contents [12]byte
	if n, err := unix.Pread(fd, contents[:], 0); err != nil || n != len(contents) || string(contents[:]) != "still mapped" {
		t.Fatalf("FD/mapping lifecycle: %q %d %v", contents, n, err)
	}
	if got, err := native.GetXattr("user.global", 0); err != nil || got != "shared" {
		t.Fatalf("unlinked inode attributes: %q %v", got, err)
	}
	for i := range a.fs.buckets {
		if info, err := os.Stat(a.fs.buckets[i].path); err != nil || !info.IsDir() {
			t.Fatalf("bucket %03d deleted: %v", i+1, err)
		}
	}
}

func TestReadDirReportsHostAndAliasIdentities(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "original"), []byte("shared inode"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(path, "dir"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("original", filepath.Join(path, "plain")); err != nil {
		t.Fatal(err)
	}
	var f fixture
	f.open(t, data, path)
	original := f.lookup("original")
	alias, err := f.root.Link(original, "alias")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	entries, err := f.readDir(f.root)
	if err != nil {
		t.Fatal(err)
	}
	got := map[string]hostDirent{}
	for _, entry := range entries {
		got[entry.Name] = entry
	}
	if len(got) != len(entries) || len(got) != 4 {
		t.Fatalf("entries: %+v", entries)
	}
	for _, name := range []string{"original", "alias", "dir", "plain"} {
		var stat unix.Stat_t
		if err := unix.Lstat(filepath.Join(path, name), &stat); err != nil {
			t.Fatal(err)
		}
		want := hostDirent{Name: name, Dev: stat.Dev, Ino: stat.Ino, Type: uint8(stat.Mode >> 12)}
		// The first conversion moved the inode into its bucket; both names are now
		// host symlinks that present the backing inode.
		if name == "original" || name == "alias" {
			want = hostDirent{Name: name, Dev: original.id.dev, Ino: original.id.ino, Type: uint8(unix.S_IFREG >> 12)}
		}
		if got[name] != want {
			t.Fatalf("%s: got %+v, want %+v", name, got[name], want)
		}
	}
}

func TestManagedRenameOverwriteExchangeAndSameInode(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	for _, name := range []string{"left", "right"} {
		if err := os.WriteFile(filepath.Join(f.path, name), []byte(name), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	left, right := f.lookup("left"), f.lookup("right")
	for _, item := range []struct {
		file *hostFile
		name string
	}{{left, "left"}, {right, "right"}} {
		alias, err := f.convert(item.file, item.name, item.name+"-alias")
		if err != nil {
			t.Fatal(err)
		}
		alias.Close()
	}
	if err := f.root.Rename("left-alias", f.root, "right-alias", unix.RENAME_EXCHANGE); err != nil {
		t.Fatal(err)
	}
	if f.lookup("left-alias").id != right.id || f.lookup("right-alias").id != left.id {
		t.Fatal("exchange lost logical identities")
	}
	if f.stat(left).Nlink != 2 || f.stat(right).Nlink != 2 {
		t.Fatal("exchange changed counts")
	}
	if err := f.root.Rename("left", f.root, "right-alias", 0); err != nil {
		t.Fatal(err)
	}
	if f.lookup("left").id != left.id || f.lookup("right-alias").id != left.id {
		t.Fatal("same-inode rename must keep both names")
	}
	if err := f.root.Rename("right-alias", f.root, "right", 0); err != nil {
		t.Fatal(err)
	}
	if f.stat(right).Nlink != 1 || f.stat(left).Nlink != 2 {
		t.Fatal("overwrite changed wrong object count")
	}
	if err := f.root.Rename("left", f.root, "left-alias", 0); err != nil {
		t.Fatal(err)
	}
	if f.stat(right).Nlink != 0 || f.stat(left).Nlink != 2 {
		t.Fatal("last overwritten alias retained original anchor")
	}
	if _, found, err := f.fs.store.findLink(right.id); err != nil || found {
		t.Fatalf("last overwrite retained row: %v %v", found, err)
	}
}

func TestFirstConversionCoordinatesWithNameOperations(t *testing.T) {
	for _, operation := range []string{"rename", "unlink", "public-rename", "public-unlink"} {
		t.Run(operation, func(t *testing.T) {
			data, path := t.TempDir(), t.TempDir()
			var a, b fixture
			a.open(t, data, path)
			b.open(t, data, path)
			for round := range 30 {
				name := fmt.Sprintf("source-%d", round)
				aliasName, renamedName := name+"-alias", name+"-renamed"
				if err := os.WriteFile(filepath.Join(path, name), []byte("original"), 0o600); err != nil {
					t.Fatal(err)
				}
				original := a.lookup(name)
				start := make(chan struct{})
				var workers sync.WaitGroup
				workers.Add(2)
				results := make(chan error, 2)
				go func() {
					defer workers.Done()
					<-start
					var alias *hostFile
					var err error
					if operation == "public-rename" || operation == "public-unlink" {
						alias, err = a.root.Link(original, aliasName)
					} else {
						alias, err = a.convert(original, name, aliasName)
					}
					if alias != nil {
						alias.Close()
					}
					results <- err
				}()
				go func() {
					defer workers.Done()
					<-start
					if operation == "rename" || operation == "public-rename" {
						results <- b.root.Rename(name, b.root, renamedName, 0)
					} else {
						results <- b.root.Unlink(name, 0)
					}
				}()
				close(start)
				done := make(chan struct{})
				go func() { workers.Wait(); close(done) }()
				select {
				case <-done:
				case <-time.After(5 * time.Second):
					t.Fatal("conversion/name operation deadlocked")
				}
				for range 2 {
					if err := <-results; err != nil && err != unix.ESTALE && err != unix.ENOENT && err != unix.EACCES && err != unix.EPERM {
						t.Fatal(err)
					}
				}
				var count uint32
				for _, candidate := range []string{name, aliasName, renamedName} {
					file, err := b.root.Lookup(candidate)
					if err == unix.ENOENT {
						continue
					}
					if err != nil {
						t.Fatal(err)
					}
					if file.id != original.id {
						t.Fatal("name points at another inode")
					}
					file.Close()
					count++
				}
				if stat := a.stat(original); stat.Nlink != count {
					t.Fatalf("round %d count=%d expected=%d", round, stat.Nlink, count)
				}
				for _, candidate := range []string{name, aliasName, renamedName} {
					if err := b.root.Unlink(candidate, 0); err != nil && err != unix.ENOENT {
						t.Fatal(err)
					}
				}
				original.Close()
			}
		})
	}
}

func TestConversionFailureRestoresOriginalAndKeepsOtherObjects(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	for _, name := range []string{"original", "other"} {
		if err := os.WriteFile(filepath.Join(f.path, name), []byte(name), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	other := f.lookup("other")
	alias, err := f.convert(other, "other", "other-alias")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	original := f.lookup("original")
	if _, err := f.fs.store.db.Exec(`CREATE TRIGGER reject_link BEFORE INSERT ON file_links BEGIN SELECT RAISE(FAIL,'injected failure'); END`); err != nil {
		t.Fatal(err)
	}
	if _, err := f.convert(original, "original", "failed-alias"); err != unix.EIO {
		t.Fatalf("injected conversion failure: %v", err)
	}
	if got := f.lookup("original"); got.id != original.id || got.alias {
		t.Fatal("failed conversion changed original name")
	}
	if _, err := f.root.Lookup("failed-alias"); err != unix.ENOENT {
		t.Fatalf("failed conversion left destination: %v", err)
	}
	if _, found, err := f.fs.store.findLink(original.id); err != nil || found {
		t.Fatalf("failed conversion left row: %v %v", found, err)
	}
	if f.stat(other).Nlink != 2 || f.lookup("other-alias").id != other.id {
		t.Fatal("failed conversion damaged another object")
	}
}

func TestFailedAliasCountUpdateRestoresUnlinkAndRename(t *testing.T) {
	for _, operation := range []string{"unlink", "rename"} {
		for _, count := range []int{1, 2} {
			t.Run(fmt.Sprintf("%s/%d", operation, count), func(t *testing.T) {
				var f fixture
				f.open(t, t.TempDir(), t.TempDir())
				for _, name := range []string{"original", "replacement"} {
					if err := os.WriteFile(filepath.Join(f.path, name), []byte(name), 0o600); err != nil {
						t.Fatal(err)
					}
				}
				original := f.lookup("original")
				alias, err := f.convert(original, "original", "alias")
				if err != nil {
					t.Fatal(err)
				}
				alias.Close()
				if count == 1 {
					if err := f.root.Unlink("original", 0); err != nil {
						t.Fatal(err)
					}
				}
				query := `CREATE TRIGGER reject_link BEFORE UPDATE ON file_links BEGIN SELECT RAISE(FAIL,'injected failure'); END`
				if count == 1 {
					query = `CREATE TRIGGER reject_link BEFORE DELETE ON file_links BEGIN SELECT RAISE(FAIL,'injected failure'); END`
				}
				if _, err := f.fs.store.db.Exec(query); err != nil {
					t.Fatal(err)
				}
				replacement := f.lookup("replacement")
				if operation == "unlink" {
					err = f.root.Unlink("alias", 0)
				} else {
					err = f.root.Rename("replacement", f.root, "alias", 0)
				}
				if err != unix.EIO {
					t.Fatalf("injected count failure: %v", err)
				}
				if f.lookup("alias").id != original.id || f.lookup("replacement").id != replacement.id {
					t.Fatal("failed operation did not restore both names")
				}
				if stat := f.stat(original); stat.Nlink != uint32(count) {
					t.Fatalf("failed operation changed count: %d", stat.Nlink)
				}
			})
		}
	}
}

func TestBucketCollisionKeepsBackingObjectsIndependent(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	type candidate struct {
		file *hostFile
		name string
	}
	seen := make(map[uint8]candidate)
	var first, second candidate
	for i := range bucketCount + 1 {
		name := fmt.Sprintf("candidate-%d", i)
		if err := os.WriteFile(filepath.Join(f.path, name), []byte(name), 0o600); err != nil {
			t.Fatal(err)
		}
		file := f.lookup(name)
		current := candidate{file: file, name: name}
		if previous, found := seen[file.id.bucket()]; found {
			first, second = previous, current
			break
		}
		seen[file.id.bucket()] = current
	}
	if first.file == nil || second.file == nil || first.file.id == second.file.id {
		t.Fatal("expected two distinct live inodes in one bucket")
	}
	for _, item := range []candidate{first, second} {
		alias, err := f.convert(item.file, item.name, item.name+"-alias")
		if err != nil {
			t.Fatal(err)
		}
		alias.Close()
	}
	firstRow, firstFound, firstErr := f.fs.store.findLink(first.file.id)
	secondRow, secondFound, secondErr := f.fs.store.findLink(second.file.id)
	if firstErr != nil || secondErr != nil || !firstFound || !secondFound || firstRow.object == secondRow.object {
		t.Fatalf("independent object IDs: %+v %+v %v %v", firstRow, secondRow, firstErr, secondErr)
	}
	if filepath.Dir(f.fs.body(firstRow)) != filepath.Dir(f.fs.body(secondRow)) {
		t.Fatal("colliding objects must share their one bucket directory")
	}
	for _, name := range []string{first.name, first.name + "-alias"} {
		if err := f.root.Unlink(name, 0); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := os.Stat(f.fs.body(firstRow)); !os.IsNotExist(err) {
		t.Fatalf("last name retained first object: %v", err)
	}
	if secondAfter, found, err := f.fs.store.findLink(second.file.id); err != nil || !found || secondAfter != secondRow {
		t.Fatalf("deleting first object changed second row: %+v %v %v", secondAfter, found, err)
	}
	if f.lookup(second.name+"-alias").id != second.file.id || f.stat(second.file).Nlink != 2 {
		t.Fatal("deleting first object damaged another object in the same bucket")
	}
	for _, item := range seen {
		if item.file.id == first.file.id || item.file.id == second.file.id {
			continue
		}
		info, err := os.Lstat(filepath.Join(f.path, item.name))
		if err != nil || !info.Mode().IsRegular() {
			t.Fatalf("ordinary host file moved into bucket: %s %v", item.name, err)
		}
	}
}

func TestAdditionalLinkFailureOnlyRemovesItsOwnName(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "source"), []byte("source"), 0o600); err != nil {
		t.Fatal(err)
	}
	original := f.lookup("source")
	alias, err := f.convert(original, "source", "kept")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	if _, err := f.fs.store.db.Exec(`CREATE TRIGGER reject_additional_link BEFORE UPDATE ON file_links BEGIN SELECT RAISE(FAIL,'injected failure'); END`); err != nil {
		t.Fatal(err)
	}
	added, err := f.root.Link(original, "new")
	if err == nil {
		// A host with real hardlinks needs no simulated-count update. Both
		// outcomes are exercised: App SELinux denies linking; shell permits it.
		defer added.Close()
		if added.alias || f.stat(original).Nlink != 3 {
			t.Fatal("native hardlink changed simulated count")
		}
		row, found, err := f.fs.store.findLink(original.id)
		if err != nil || !found || row.count != 2 {
			t.Fatalf("native link used simulated counter: %+v %v %v", row, found, err)
		}
	} else {
		if err != unix.EIO {
			t.Fatalf("injected additional-link failure: %v", err)
		}
		if _, err := f.root.Lookup("new"); err != unix.ENOENT {
			t.Fatalf("failed simulated link left a new name: %v", err)
		}
		if f.stat(original).Nlink != 2 {
			t.Fatal("failed simulated link changed count")
		}
	}
	if f.lookup("kept").id != original.id || f.lookup("source").id != original.id {
		t.Fatal("failed new-name publication damaged existing names")
	}
}

func TestFirstConversionWithRestrictedSourceParent(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "source"), []byte("source"), 0o600); err != nil {
		t.Fatal(err)
	}
	original := f.lookup("source")
	if err := f.root.Chmod(0); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = unix.Chmod(f.path, 0o700) })
	// The provisional parent observation must use the same DAC scope as
	// Lookup. It must not reject before the complete name lock set exists.
	origin, err := original.sourceName()
	if err != nil {
		t.Fatal(err)
	}
	origin.parent.Close()
	fd, err := unix.Open(t.TempDir(), unix.O_PATH|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	dest, err := f.fs.importRoot(fd, false)
	if err != nil {
		t.Fatal(err)
	}
	defer dest.Close()
	linked, err := dest.Link(original, "linked")
	if err != nil {
		t.Fatal(err)
	}
	defer linked.Close()
	if stat := f.stat(f.root); stat.Mode&0o7777 != 0 {
		t.Fatalf("first conversion retained temporary parent permissions: %#o", stat.Mode)
	}
	if linked.id != original.id || f.stat(original).Nlink != 2 {
		t.Fatal("first conversion changed the original inode")
	}
}

func TestConcurrentPublicLinksShareFirstConversion(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var a, b fixture
	a.open(t, data, path)
	b.open(t, data, path)
	for round := range 40 {
		name := fmt.Sprintf("source-%d", round)
		if err := os.WriteFile(filepath.Join(path, name), []byte("source"), 0o600); err != nil {
			t.Fatal(err)
		}
		first, second := a.lookup(name), b.lookup(name)
		start := make(chan struct{})
		results := make(chan error, 2)
		for _, operation := range []struct {
			parent *hostFile
			source *hostFile
			name   string
		}{{a.root, first, name + "-first"}, {b.root, second, name + "-second"}} {
			go func() {
				<-start
				linked, err := operation.parent.Link(operation.source, operation.name)
				if linked != nil {
					linked.Close()
				}
				results <- err
			}()
		}
		close(start)
		for range 2 {
			select {
			case err := <-results:
				if err != nil {
					t.Fatalf("concurrent first link: %v", err)
				}
			case <-time.After(5 * time.Second):
				t.Fatal("concurrent first links did not finish")
			}
		}
		if stat := a.stat(first); stat.Nlink != 3 {
			t.Fatalf("concurrent first link count: %d", stat.Nlink)
		}
		for _, candidate := range []string{name, name + "-first", name + "-second"} {
			if got := b.lookup(candidate); got.id != first.id {
				t.Fatal("concurrent first links split the original inode")
			}
			if err := b.root.Unlink(candidate, 0); err != nil {
				t.Fatal(err)
			}
		}
		first.Close()
		second.Close()
	}
}
