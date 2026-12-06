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

func TestLiveCreateSurvivesPeerRecovery(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var writer, peer fixture
	writer.open(t, data, path)
	peer.open(t, data, path)
	writer.fs.onStep = func(point string, _ *operation) {
		if point != "created" {
			return
		}
		// A peer can run recovery precisely when its independent directory FD gets EX.
		switch err := peer.fs.namespace.flock(unix.LOCK_EX | unix.LOCK_NB); err {
		case unix.EWOULDBLOCK:
		case nil:
			if err := peer.fs.recoverLocked(nil); err != nil {
				t.Error(err)
			}
			if err := peer.fs.namespace.flock(unix.LOCK_UN); err != nil {
				t.Error(err)
			}
		default:
			t.Error(err)
		}
	}
	file, fd, err := writer.root.Create("new", unix.O_RDWR, 0o600, 42, 43)
	if err != nil {
		t.Fatal(err)
	}
	file.Close()
	_ = unix.Close(fd)
	if stat := peer.stat(peer.lookup("new")); stat.Uid != 42 || stat.Gid != 43 {
		t.Fatalf("published owner: %d:%d", stat.Uid, stat.Gid)
	}
}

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

func TestRecoveryWaitsForAncestorMetadataReaders(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	directory := filepath.Join(path, "restricted")
	if err := os.Mkdir(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(directory, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	var reader, recovery fixture
	reader.open(t, data, path)
	recovery.open(t, data, path)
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
	recovery.fs.onStep = func(point string, op *operation) {
		if point == "mode-added" && op.Original == ancestor.id {
			added <- struct{}{}
		}
	}
	done := make(chan error, 1)
	go func() {
		if err := recovery.fs.namespace.lock(true); err != nil {
			done <- err
			return
		}
		defer recovery.fs.namespace.unlock(true)
		file, err := recovery.fs.openRecoveryPath(filepath.Join(directory, "file"), true)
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
		t.Fatal("recovery did not finish after reader released")
	}
	if premature {
		t.Fatal("recovery changed ancestor mode while its metadata reader was active")
	}
	select {
	case <-added:
	default:
		t.Fatal("recovery did not exercise temporary ancestor permissions")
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
	writer.fs.onStep = func(point string, op *operation) {
		if point == "mode-added" && op.Original == original.id {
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
	// Native dirfd operations do not search the ancestors of the held directory.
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
					// This live directory has exactly the text reported for the
					// unlinked FD. A matching path must still match the inode.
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
				for bucket := 0; bucket < bucketCount; bucket++ {
					if pending := f.fs.store.pending(uint8(bucket)); pending != 0 {
						t.Fatalf("pending operations in bucket %d: %d", bucket, pending)
					}
				}
			})
		}
	}
}
