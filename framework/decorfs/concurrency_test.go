//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func TestObservationOverlappingPeerWriterRunsUnderLease(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, writer fixture
	reader.open(t, data, path)
	writer.open(t, data, path)
	observed, written := reader.lookup("file"), writer.lookup("file")
	runs := 0
	var value string
	err := reader.fs.observe(func() error {
		runs++
		var err error
		value, err = reader.fs.store.get(observed.id, "user.key", 0)
		if runs == 1 {
			// The peer commits while this run is in flight.
			if err := written.SetXattr("user.key", "peer", 0); err != nil {
				t.Fatal(err)
			}
		}
		return err
	}, observed)
	if err != nil || runs != 2 || value != "peer" {
		t.Fatalf("observation: value=%q runs=%d err=%v, want the peer's value from a second run", value, runs, err)
	}
	// A writer that dies inside leaves the sequence odd; the shared lease of
	// the next observation settles it.
	bucket := observed.id.bucket()
	writer.fs.store.state.enterWrite(bucket)
	if err := reader.fs.observe(func() error { return nil }, observed); err != nil {
		t.Fatal(err)
	}
	if lease := reader.fs.store.state.lease(bucket); lease&1 != 0 {
		t.Fatalf("lease %d still odd after a shared lease", lease)
	}
}

func TestRestrictedPathWaitsForAncestorMetadataReaders(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	directory := filepath.Join(path, "restricted")
	if err := os.Mkdir(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(directory, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, walker fixture
	reader.open(t, data, path)
	walker.open(t, data, path)
	ancestor := reader.lookup("restricted")
	t.Cleanup(func() {
		if err := os.Chmod(directory, 0o700); err != nil {
			t.Error(err)
		}
	})
	if err := ancestor.Chmod(0); err != nil {
		t.Fatal(err)
	}
	release, err := reader.fs.lockFiles(false, ancestor)
	if err != nil {
		t.Fatal(err)
	}
	added := make(chan struct{}, 1)
	walker.fs.onDAC = func(point string, id fileID) {
		if point == "mode-added" && id == ancestor.id {
			added <- struct{}{}
		}
	}
	done := make(chan error, 1)
	go func() {
		file, err := walker.fs.openRestrictedPath(filepath.Join(directory, "file"), nil, false)
		if file != nil {
			file.Close()
		}
		done <- err
	}()
	premature := false
	select {
	case <-added:
		premature = true
	case <-time.After(100 * time.Millisecond):
	}
	release()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("restricted path walk did not finish after reader released")
	}
	if premature {
		t.Fatal("restricted path walk changed ancestor mode while its metadata reader was active")
	}
	select {
	case <-added:
	default:
		t.Fatal("restricted path walk did not exercise temporary ancestor permissions")
	}
	if stat := reader.stat(ancestor); uint32(stat.Mode)&0o7777 != 0 {
		t.Fatalf("ancestor mode not restored: %#o", stat.Mode)
	}
}

func TestLookupPinsIdentityWhileChildAttributesRemainCoordinated(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var writer, reader fixture
	writer.open(t, data, path)
	reader.open(t, data, path)
	var original *HostFile
	var name string
	for i := range 32 {
		name = "file-" + strconv.Itoa(i)
		if err := os.WriteFile(filepath.Join(path, name), nil, 0o600); err != nil {
			t.Fatal(err)
		}
		file := writer.lookup(name)
		if file.id.bucket() != writer.root.id.bucket() {
			original = file
			break
		}
	}
	if original == nil {
		t.Fatal("could not find a distinct inode bucket")
	}
	if err := original.Chmod(0); err != nil {
		t.Fatal(err)
	}
	added := make(chan struct{})
	resume := make(chan struct{})
	var resumed sync.Once
	release := func() { resumed.Do(func() { close(resume) }) }
	defer release()
	writer.fs.onDAC = func(point string, id fileID) {
		if point == "mode-added" && id == original.id {
			close(added)
			<-resume
		}
	}
	written := make(chan error, 1)
	go func() {
		fd, err := original.Open(unix.O_RDONLY)
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		written <- err
	}()
	select {
	case <-added:
	case <-time.After(5 * time.Second):
		t.Fatal("writer did not enter temporary access")
	}
	lookedUp := make(chan *HostFile, 1)
	lookupFailure := make(chan error, 1)
	go func() {
		file, err := reader.root.Lookup(name)
		if err != nil {
			lookupFailure <- err
			return
		}
		lookedUp <- file
	}()
	var child *HostFile
	select {
	case child = <-lookedUp:
	case err := <-lookupFailure:
		t.Fatal(err)
	case <-time.After(5 * time.Second):
		release()
		if err := <-written; err != nil {
			t.Error(err)
		}
		select {
		case file := <-lookedUp:
			file.Close()
		case err := <-lookupFailure:
			t.Error(err)
		}
		t.Fatal("identity-only lookup waited for mutable child attributes")
	}
	defer child.Close()
	if child.id != original.id {
		t.Fatal("lookup changed the pinned inode")
	}
	observed := make(chan unix.Statx_t, 1)
	statFailure := make(chan error, 1)
	go func() {
		var stat unix.Statx_t
		if err := child.Stat(child.FD(), &stat); err != nil {
			statFailure <- err
			return
		}
		observed <- stat
	}()
	premature := false
	select {
	case <-observed:
		premature = true
	case err := <-statFailure:
		t.Fatal(err)
	case <-time.After(100 * time.Millisecond):
	}
	release()
	if err := <-written; err != nil {
		t.Fatal(err)
	}
	if premature {
		t.Fatal("stat exposed the writer's temporary permissions")
	}
	select {
	case stat := <-observed:
		if uint32(stat.Mode)&0o7777 != 0 {
			t.Fatalf("temporary mode leaked: %#o", stat.Mode)
		}
	case err := <-statFailure:
		t.Fatal(err)
	case <-time.After(5 * time.Second):
		t.Fatal("stat did not finish after the writer restored its mode")
	}
}

func TestCreateThroughDirectoryFDWithUnsearchableAncestor(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	ancestorPath := filepath.Join(f.path, "ancestor")
	if err := os.MkdirAll(filepath.Join(ancestorPath, "parent"), 0o700); err != nil {
		t.Fatal(err)
	}
	ancestor := f.lookup("ancestor")
	parentFile, err := ancestor.Lookup("parent")
	if err != nil {
		t.Fatal(err)
	}
	defer parentFile.Close()
	parent := parentFile
	if err := ancestor.Chmod(0); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.Chmod(ancestorPath, 0o700); err != nil {
			t.Error(err)
		}
	})
	probe, err := unix.Openat(parent.FD(), "native-probe", unix.O_CREAT|unix.O_EXCL|unix.O_WRONLY|unix.O_CLOEXEC, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	_ = unix.Close(probe)
	if err := unix.Unlinkat(parent.FD(), "native-probe", 0); err != nil {
		t.Fatal(err)
	}
	child, dataFD, err := parent.Create("new", unix.O_RDWR, 0o600, 42, 43)
	if err != nil {
		t.Fatalf("backend rejected a valid held-directory operation: %v", err)
	}
	defer child.Close()
	defer func() { _ = unix.Close(dataFD) }()
	if stat := f.stat(child); stat.Uid != 42 || stat.Gid != 43 {
		t.Fatalf("new attributes incomplete: %+v", stat)
	}
}

func TestDirectoryLocatorDistinguishesDeletedSuffixFromUnlinkedInode(t *testing.T) {
	for _, inaccessible := range []bool{false, true} {
		for _, removed := range []bool{false, true} {
			t.Run("inaccessible="+strconv.FormatBool(inaccessible)+"/removed="+strconv.FormatBool(removed), func(t *testing.T) {
				var f fixture
				f.open(t, t.TempDir(), t.TempDir())
				ancestorPath := filepath.Join(f.path, "ancestor")
				parentPath := filepath.Join(ancestorPath, "parent (deleted)")
				if err := os.MkdirAll(parentPath, 0o700); err != nil {
					t.Fatal(err)
				}
				ancestor := f.lookup("ancestor")
				parentFile, err := ancestor.Lookup("parent (deleted)")
				if err != nil {
					t.Fatal(err)
				}
				defer parentFile.Close()
				parent := parentFile
				if removed {
					if err := os.Remove(parentPath); err != nil {
						t.Fatal(err)
					}
					if err := os.Mkdir(parentPath+" (deleted)", 0o700); err != nil {
						t.Fatal(err)
					}
				}
				if inaccessible {
					if err := ancestor.Chmod(0); err != nil {
						t.Fatal(err)
					}
					t.Cleanup(func() {
						if err := os.Chmod(ancestorPath, 0o700); err != nil {
							t.Error(err)
						}
					})
				}
				probe, nativeErr := unix.Openat(parent.FD(), "native-probe", unix.O_CREAT|unix.O_EXCL|unix.O_WRONLY|unix.O_CLOEXEC, 0o600)
				if nativeErr == nil {
					_ = unix.Close(probe)
					if err := unix.Unlinkat(parent.FD(), "native-probe", 0); err != nil {
						t.Fatal(err)
					}
				}
				child, dataFD, backendErr := parent.Create("new", unix.O_RDWR, 0o600, 42, 43)
				if child != nil {
					defer child.Close()
				}
				if dataFD >= 0 {
					defer func() { _ = unix.Close(dataFD) }()
				}
				if removed {
					if nativeErr != unix.ENOENT || backendErr != nativeErr || parent.locator() != "" {
						t.Fatalf("unlinked directory: native=%v backend=%v locator=%q", nativeErr, backendErr, parent.locator())
					}
				} else {
					if nativeErr != nil || backendErr != nil {
						t.Fatalf("live directory: native=%v backend=%v", nativeErr, backendErr)
					}
					if stat := f.stat(child); stat.Uid != 42 || stat.Gid != 43 {
						t.Fatalf("incomplete birth attributes: %+v", stat)
					}
				}
			})
		}
	}
}

func TestSameBucketNestedDACAndRestrictedSymlinkResolve(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	var f fixture
	f.open(t, data, root)

	// 1. Find two files in the same bucket, simulate nested pushDAC/popDAC, and
	// verify neither clobbers the other and restoreDAC restores both records.
	byBucket := make(map[uint8]*HostFile)
	var first, second *HostFile
	var p1, p2 string
	for i := range 512 {
		name := "same-bkt-" + strconv.Itoa(i)
		full := filepath.Join(root, name)
		if err := os.WriteFile(full, nil, 0o000); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = os.Chmod(full, 0o600) })
		hf := f.lookup(name)
		b := hf.id.bucket()
		if prev, ok := byBucket[b]; ok {
			first, second = prev, hf
			p1, p2 = prev.locator(), hf.locator()
			break
		}
		byBucket[b] = hf
	}
	if first == nil || second == nil {
		t.Fatal("failed to find two files in the same bucket")
	}
	b := first.id.bucket()
	unlock, err := f.fs.lockBuckets(true, b)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.fs.pushDAC(b, first.id, unix.S_IRUSR, p1); err != nil {
		unlock()
		t.Fatal(err)
	}
	if err := f.fs.pushDAC(b, second.id, unix.S_IWUSR, p2); err != nil {
		unlock()
		t.Fatal(err)
	}
	// Pop only second; first must remain persisted in the DAC journal.
	if err := f.fs.popDAC(b, second.id, unix.S_IWUSR, p2); err != nil {
		unlock()
		t.Fatal(err)
	}
	if !f.fs.store.state.dacPending(b) {
		unlock()
		t.Fatal("dacPending cleared while outer same-bucket DAC record was still active")
	}
	// Re-push second and simulate crash with both widened on disk.
	if err := f.fs.pushDAC(b, second.id, unix.S_IWUSR, p2); err != nil {
		unlock()
		t.Fatal(err)
	}
	if err := first.chmodLocked(0o400); err != nil {
		unlock()
		t.Fatal(err)
	}
	if err := second.chmodLocked(0o200); err != nil {
		unlock()
		t.Fatal(err)
	}
	f.fs.buckets[b].dacStack = nil
	unlock()

	restored, err := f.fs.restoreDAC(b, false)
	if err != nil || !restored {
		t.Fatalf("restoreDAC = (%v, %v), want (true, nil)", restored, err)
	}
	if got := f.stat(first).Mode & 0o7777; got != 0 {
		t.Fatalf("first mode after restoreDAC = %#o, want 0", got)
	}
	if got := f.stat(second).Mode & 0o7777; got != 0 {
		t.Fatalf("second mode after restoreDAC = %#o, want 0", got)
	}

	// 2. Resolve through an intermediate symlink leading into a 0000 directory.
	realDir := filepath.Join(root, "real-dir")
	restrictedSub := filepath.Join(realDir, "locked")
	if err := os.MkdirAll(restrictedSub, 0o700); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(restrictedSub, 0o700) })
	targetFile := filepath.Join(restrictedSub, "leaf")
	if err := os.WriteFile(targetFile, []byte("ok"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(realDir, filepath.Join(root, "dir-link")); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(restrictedSub, 0o000); err != nil {
		t.Fatal(err)
	}
	resolved, err := f.fs.Resolve(filepath.Join(root, "dir-link", "locked", "leaf"), false)
	if err != nil {
		t.Fatalf("Resolve via symlink + 0000 dir: %v", err)
	}
	resolved.Close()
}

func TestConcurrentRenameUnlinkWithL2SAliasPreservesLinkCount(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())

	if err := os.WriteFile(filepath.Join(f.path, "anchor"), []byte("payload"), 0o600); err != nil {
		t.Fatal(err)
	}
	anchor := f.lookup("anchor")
	initAlias, err := f.convert(anchor, "anchor", "init-alias")
	if err != nil {
		t.Fatal(err)
	}
	initAlias.Close()
	if err := f.root.Unlink("init-alias", 0); err != nil {
		t.Fatal(err)
	}

	// Race concurrent Link/Rename/Unlink on shared names so any TOCTOU missing
	// an alias refcount decrement drifts anchor's nlink away from 1.
	const rounds = 40
	for range rounds {
		if err := os.WriteFile(filepath.Join(f.path, "victim"), []byte("v"), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(f.path, "mover"), []byte("m"), 0o600); err != nil {
			t.Fatal(err)
		}
		alias, err := f.root.Link(anchor, "staging-alias")
		if err != nil {
			t.Fatal(err)
		}
		alias.Close()

		var wg sync.WaitGroup
		wg.Add(3)
		go func() {
			defer wg.Done()
			_ = f.root.Rename("staging-alias", f.root, "victim", 0)
		}()
		go func() {
			defer wg.Done()
			_ = f.root.Unlink("victim", 0)
		}()
		go func() {
			defer wg.Done()
			_ = f.root.Rename("mover", f.root, "victim", 0)
		}()
		wg.Wait()

		_ = f.root.Unlink("staging-alias", 0)
		_ = f.root.Unlink("victim", 0)
		_ = f.root.Unlink("mover", 0)
	}

	if got := f.stat(anchor).Nlink; got != 1 {
		t.Fatalf("anchor nlink drifted to %d after concurrent Rename/Unlink with l2s alias, want 1", got)
	}
}
