package cache

import (
	"context"
	"errors"
	"fmt"
	"github.com/LukeXeon/rosetta/core/assets"
	"io"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"
)

type fixture struct {
	t        *testing.T
	root, db string
}

func TestPendingViewsRetainOriginalFDUntilLastReader(t *testing.T) {
	f := fixture{t: t, root: t.TempDir()}
	file := f.file("data")
	p := &payload{file: file, references: 1, capacity: 4}
	o := &object{payload: p, length: 4}
	first, err := o.snapshot(f.root)
	if err != nil {
		t.Fatal(err)
	}
	second, err := o.snapshot(f.root)
	if err != nil {
		t.Fatal(err)
	}
	if first.file != file || second.file != file {
		t.Fatal("pending view duplicated its original FD")
	}
	o.retire()
	first.close()
	var data [4]byte
	if _, err := second.file.ReadAt(data[:], 0); err != nil || string(data[:]) != "data" {
		t.Fatalf("reader lost its reference: %q %v", data, err)
	}
	second.close()
	if _, err := file.ReadAt(data[:], 0); !errors.Is(err, os.ErrClosed) {
		t.Fatalf("last reference did not close: %v", err)
	}
}

func (f *fixture) open(container string) *Store {
	f.t.Helper()
	s, err := Open(f.db, f.root, container, assets.New())
	if err != nil {
		f.t.Fatal(err)
	}
	f.t.Cleanup(func() { _ = s.Close() })
	return s
}
func (f *fixture) file(content string) *os.File {
	f.t.Helper()
	file, err := os.CreateTemp(f.root, "payload-")
	if err != nil {
		f.t.Fatal(err)
	}
	if _, err = file.WriteString(content); err != nil {
		f.t.Fatal(err)
	}
	f.t.Cleanup(func() { _ = file.Close() })
	return file
}
func (f *fixture) rows(s *Store, count int) {
	f.t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		var actual int
		err := s.db.QueryRow("SELECT COUNT(*) FROM native_cache_objects WHERE container_id=?", s.container).Scan(&actual)
		if err == nil && actual == count && s.reservedObjects.Load() == 0 {
			return
		}
		time.Sleep(time.Millisecond)
	}
	f.t.Fatalf("persistence did not reach %d rows", count)
}
func (f *fixture) read(reply *LoadResult, entry int) string {
	f.t.Helper()
	item := reply.Entries[entry]
	bytes, err := io.ReadAll(io.NewSectionReader(reply.Files[item.FD], int64(item.Offset), int64(item.Length)))
	if err != nil {
		f.t.Fatal(err)
	}
	return string(bytes)
}

func (f *fixture) seedDiskObjects(container string, count int) {
	f.t.Helper()
	s := f.open(container)
	s.halt()
	tx, err := s.db.BeginTx(context.Background(), nil)
	if err != nil {
		f.t.Fatal(err)
	}
	defer func() { _ = tx.Rollback() }()
	for i := 0; i < count; i++ {
		key := Key{"group", fmt.Sprintf("old-%03d", i)}
		path := s.location(key)
		full := filepath.Join(s.root, path)
		if err = os.MkdirAll(filepath.Dir(full), 0700); err != nil {
			f.t.Fatal(err)
		}
		file, err := os.Create(full)
		if err != nil {
			f.t.Fatal(err)
		}
		err = file.Truncate(MaximumBytes)
		_ = file.Close()
		if err != nil {
			f.t.Fatal(err)
		}
		if _, err = tx.Exec("INSERT INTO native_cache_objects VALUES(?,?,?,?,?,?)", container, key.Group, key.Key, path, MaximumBytes, int64(i+1)); err != nil {
			f.t.Fatal(err)
		}
	}
	if err = tx.Commit(); err != nil {
		f.t.Fatal(err)
	}
}

func TestSharedDatabaseContainerIsolationAndOriginalFD(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "databases", "rosetta.db")}
	a, b := f.open("a"), f.open("b")
	if _, err := a.db.Exec("CREATE TABLE containers(id TEXT PRIMARY KEY); INSERT INTO containers VALUES('kept')"); err != nil {
		t.Fatal(err)
	}
	var version string
	if err := a.db.QueryRow("SELECT sqlite_version()").Scan(&version); err != nil {
		t.Fatal(err)
	}
	t.Log("SQLite", version)
	for i, s := range []*Store{a, b} {
		file := f.file(fmt.Sprintf("container-%d", i))
		status, err := s.Store([]StorageEntry{{"source", "bundle", 0, 11}, {"source", "empty", 0, 0}}, file)
		_ = file.Close()
		if err != nil || len(status) != 2 || status[0] != 0 || status[1] != 0 {
			t.Fatalf("publish: %v %v", status, err)
		}
	}
	for i, s := range []*Store{a, b} {
		reply, err := s.Load([]Query{{"source", "bundle"}, {"source", "empty"}, {"source", "missing"}})
		if err != nil {
			t.Fatal(err)
		}
		if reply.Results[0] != (Result{0, 1}) || reply.Results[1] != (Result{0, 1}) || reply.Results[2] != (Result{1, 0}) ||
			f.read(reply, 0) != fmt.Sprintf("container-%d", i) || f.read(reply, 1) != "" {
			t.Fatalf("isolated fetch: %+v", reply.Results)
		}
		f.rows(s, 2)
		status, err := s.Remove([]Key{{"source", "bundle"}, {"source", "empty"}})
		if err != nil || status[0] != 0 || status[1] != 0 {
			t.Fatalf("remove: %v %v", status, err)
		}
		f.rows(s, 0)
		if f.read(reply, 0) != fmt.Sprintf("container-%d", i) {
			t.Fatal("unlink broke an open snapshot")
		}
		reply.Close()
	}
	var container string
	if err := b.db.QueryRow("SELECT id FROM containers").Scan(&container); err != nil || container != "kept" {
		t.Fatal("cache damaged a business table", err)
	}
}

func TestFirstWriterRangesPersistenceAndRestart(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	s := f.open("container")
	file := f.file("prefix:first:second")
	status, err := s.Store([]StorageEntry{{"group", "first", 7, 5}, {"group", "second", 13, 6}, {"group", "first", 0, 6}}, file)
	_ = file.Close()
	if err != nil || len(status) != 3 || status[0] != 0 || status[1] != 0 || status[2] != 1 {
		t.Fatalf("first writer: %v %v", status, err)
	}
	f.rows(s, 2)
	_ = s.Close()
	s = f.open("container")
	reply, err := s.Load([]Query{{"group", "first"}, {"group", "second"}})
	if err != nil {
		t.Fatal(err)
	}
	defer reply.Close()
	if len(reply.Entries) != 2 || f.read(reply, 0) != "first" || f.read(reply, 1) != "second" {
		t.Fatal("restart lost immutable ranges")
	}
	for _, entry := range reply.Entries {
		if entry.Offset != 0 {
			t.Fatal("persistent file still references original staging offset")
		}
		file := reply.Files[entry.FD]
		expected, err := os.Stat(filepath.Join(s.root, s.location(Key{entry.Group, entry.Key})))
		if err != nil {
			t.Fatal(err)
		}
		actual, err := file.Stat()
		if err != nil || !os.SameFile(actual, expected) {
			t.Fatal("Load returned a copied file", err)
		}
	}
}

func TestConcurrentStoreLoadRemoveAndCompleteLedger(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	s := f.open("container")
	file := f.file("data")
	var group sync.WaitGroup
	errors := make(chan error, 80)
	for i := 0; i < 80; i++ {
		group.Go(func() {
			key := fmt.Sprintf("key-%d", i)
			status, err := s.Store([]StorageEntry{{"group", key, 0, 4}}, file)
			if err != nil || status[0] != 0 {
				errors <- fmt.Errorf("publish %s: %v %v", key, status, err)
				return
			}
			reply, err := s.Load([]Query{{"group", key}})
			if err != nil {
				errors <- err
				return
			}
			if reply.Results[0] != (Result{0, 1}) {
				errors <- fmt.Errorf("immediate visibility: %s %+v", key, reply.Results)
			}
			reply.Close()
		})
	}
	group.Wait()
	close(errors)
	for err := range errors {
		t.Error(err)
	}
	f.rows(s, 80)
	ledger := s.Ledger()
	if len(ledger.Entries) != 80 || !ledger.Available {
		t.Fatalf("complete ledger: %+v", ledger)
	}
	queries := make([]Query, MaximumEntries)
	for i := range queries {
		queries[i] = Query{"group", fmt.Sprintf("key-%d", i)}
	}
	reply, err := s.Load(queries)
	if err != nil {
		t.Fatal(err)
	}
	if len(reply.Files) != MaximumEntries {
		t.Fatalf("exact batch: %+v", reply.Results)
	}
	reply.Close()
	// Same-key removal followed by publication must retain the new directory row.
	for i := 0; i < 32; i++ {
		key := fmt.Sprintf("key-%d", i)
		if _, err := s.Remove([]Key{{"group", key}}); err != nil {
			t.Fatal(err)
		}
		if _, err := s.Store([]StorageEntry{{"group", key, 0, 4}}, file); err != nil {
			t.Fatal(err)
		}
	}
	f.rows(s, 80)
	reply, err = s.Load([]Query{{"group", "key-0"}})
	if err != nil {
		t.Fatal(err)
	}
	defer reply.Close()
	if reply.Results[0] != (Result{0, 1}) || f.read(reply, 0) != "data" {
		t.Fatal("remove/republication lost the final file")
	}
}

func TestInvalidRangesMissingFilesAndStoppedService(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	s := f.open("container")
	file := f.file("data")
	for _, entry := range []StorageEntry{{"group", "bad", 5, 0}, {"group", "bad", 3, 2}, {"group", "bad", ^uint64(0), 1}} {
		if _, err := s.Store([]StorageEntry{entry}, file); err == nil {
			t.Fatal("invalid range accepted")
		}
	}
	if _, err := s.Store([]StorageEntry{{"group", "valid", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	f.rows(s, 1)
	if err := os.Remove(filepath.Join(s.root, s.location(Key{"group", "valid"}))); err != nil {
		t.Fatal(err)
	}
	reply, err := s.Load([]Query{{"group", "valid"}})
	if err != nil {
		t.Fatal(err)
	}
	reply.Close()
	if reply.Results[0] != (Result{1, 0}) {
		t.Fatal("missing file was a hit")
	}
	f.rows(s, 0)
	_ = s.Close()
	status, err := s.Store([]StorageEntry{{"group", "stopped", 0, 4}}, file)
	if err != nil || status[0] != 3 {
		t.Fatalf("stopped service: %v %v", status, err)
	}
}

func TestRecoveryCleansOnlyItsContainerPartition(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	a, b := f.open("a"), f.open("b")
	file := f.file("data")
	if _, err := a.Store([]StorageEntry{{"group", "missing", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	f.rows(a, 1)
	_ = a.Close()
	missing := filepath.Join(a.root, a.location(Key{"group", "missing"}))
	if err := os.Remove(missing); err != nil {
		t.Fatal(err)
	}
	orphan := filepath.Join(filepath.Dir(missing), ".pending-orphan")
	if err := os.WriteFile(orphan, []byte("orphan"), 0600); err != nil {
		t.Fatal(err)
	}
	other := filepath.Join(b.root, b.location(Key{"group", "other-orphan"}))
	if err := os.MkdirAll(filepath.Dir(other), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(other, []byte("other"), 0600); err != nil {
		t.Fatal(err)
	}
	a = f.open("a")
	f.rows(a, 0)
	if _, err := os.Stat(orphan); !os.IsNotExist(err) {
		t.Fatal("orphan survived recovery", err)
	}
	if bytes, err := os.ReadFile(other); err != nil || string(bytes) != "other" {
		t.Fatal("recovery crossed container boundary", err)
	}
}

func TestBackpressureDoesNotWaitForDatabaseWriter(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	s := f.open("container")
	file := f.file("")
	// Hold this connection while persistence tries to enter a transaction.
	// The native API must continue publishing/fetching from owned pending FDs.
	tx, err := s.db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback() }()
	start := time.Now()
	for batch := 0; batch < pendingObjects/MaximumEntries; batch++ {
		entries := make([]StorageEntry, MaximumEntries)
		for i := range entries {
			entries[i] = StorageEntry{"group", fmt.Sprintf("key-%d", batch*MaximumEntries+i), 0, 0}
		}
		status, err := s.Store(entries, file)
		if err != nil {
			t.Fatal(err)
		}
		for _, value := range status {
			if value != 0 {
				t.Fatal("premature backpressure", value)
			}
		}
	}
	status, err := s.Store([]StorageEntry{{"group", "overflow", 0, 0}}, file)
	if err != nil || status[0] != 2 {
		t.Fatalf("bounded admission: %v %v", status, err)
	}
	if time.Since(start) > 2*time.Second {
		t.Fatal("API waited for the database writer")
	}
	reply, err := s.Load([]Query{{"group", "key-0"}})
	if err != nil {
		t.Fatal(err)
	}
	reply.Close()
	if reply.Results[0] != (Result{0, 1}) {
		t.Fatal("blocked persistence hid pending content")
	}
}

func TestPurgeReservesScopeUntilFilesAndRowsAreGone(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	a, b := f.open("a"), f.open("b")
	file := f.file("data")
	for _, store := range []*Store{a, b} {
		if _, err := store.Store([]StorageEntry{{"group", "bundle", 0, 4}}, file); err != nil {
			t.Fatal(err)
		}
		f.rows(store, 1)
	}
	snapshot, err := a.Load([]Query{{"group", "bundle"}})
	if err != nil {
		t.Fatal(err)
	}
	defer snapshot.Close()
	if err = a.Purge(); err != nil {
		t.Fatal(err)
	}
	f.rows(a, 0)
	if f.read(snapshot, 0) != "data" {
		t.Fatal("purge broke an already-open file")
	}
	f.rows(b, 1)
	other, err := b.Load([]Query{{"group", "bundle"}})
	if err != nil {
		t.Fatal(err)
	}
	defer other.Close()
	if f.read(other, 0) != "data" {
		t.Fatal("purge crossed container boundary")
	}
	recreated := f.open("a")
	reply, err := recreated.Load([]Query{{"group", "bundle"}})
	if err != nil {
		t.Fatal(err)
	}
	defer reply.Close()
	if reply.Results[0] != (Result{1, 0}) {
		t.Fatal("recreated container inherited its old cache")
	}
}

func TestOtherDatabaseWriterDoesNotBlockCacheAPI(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	cache, manager := f.open("cache"), f.open("manager")
	if _, err := manager.db.Exec("CREATE TABLE management(value INTEGER); INSERT INTO management VALUES(0)"); err != nil {
		t.Fatal(err)
	}
	tx, err := manager.db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err = tx.Exec("UPDATE management SET value=1"); err != nil {
		t.Fatal(err)
	}
	file := f.file("pending")
	start := time.Now()
	status, err := cache.Store([]StorageEntry{{"group", "object", 0, 7}}, file)
	if err != nil || status[0] != 0 {
		t.Fatalf("publish while writer holds WAL: %v %v", status, err)
	}
	reply, err := cache.Load([]Query{{"group", "object"}})
	if err != nil {
		t.Fatal(err)
	}
	if f.read(reply, 0) != "pending" {
		t.Fatal("pending FD content changed")
	}
	reply.Close()
	if time.Since(start) > 100*time.Millisecond {
		t.Fatal("cache API waited for SQLite writer")
	}
	// Force one background busy timeout before releasing the independent writer.
	time.Sleep(80 * time.Millisecond)
	if err = tx.Commit(); err != nil {
		t.Fatal(err)
	}
	f.rows(cache, 1)
	var management int
	if err = manager.db.QueryRow("SELECT value FROM management").Scan(&management); err != nil || management != 1 {
		t.Fatal("cache disturbed manager transaction", err)
	}
}

func TestCloseCancelsBlockedPersistenceWithoutDraining(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	cache, manager := f.open("cache"), f.open("manager")
	if _, err := manager.db.Exec("CREATE TABLE management(value INTEGER); INSERT INTO management VALUES(0)"); err != nil {
		t.Fatal(err)
	}
	tx, err := manager.db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err = tx.Exec("UPDATE management SET value=1"); err != nil {
		t.Fatal(err)
	}
	file := f.file("pending")
	if _, err = cache.Store([]StorageEntry{{"group", "object", 0, 7}}, file); err != nil {
		t.Fatal(err)
	}
	time.Sleep(10 * time.Millisecond)
	closed := make(chan error, 1)
	go func() { closed <- cache.Close() }()
	select {
	case err := <-closed:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(time.Second):
		t.Fatal("stop waited for the unrelated database writer")
	}
}

func TestGlobalDiskEvictionPreservesOtherContainerAndOpenFD(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	// Build valid sparse persistent objects, as recovery would find after a
	// restart. This exercises the real 256 MiB quota without writing 256 MiB.
	f.seedDiskObjects("old", 257)
	cache := f.open("old")
	other := f.open("other")
	payload := f.file("keep")
	if _, err := other.Store([]StorageEntry{{"group", "recent", 0, 4}}, payload); err != nil {
		t.Fatal(err)
	}
	f.rows(other, 1)
	view, err := cache.Load([]Query{{"group", "old-000"}})
	if err != nil {
		t.Fatal(err)
	}
	defer view.Close()
	// Keep this object oldest for eviction despite obtaining its open view.
	part := cache.partition(Key{"group", "old-000"})
	part.mu.RLock()
	object := part.objects[Key{"group", "old-000"}]
	part.mu.RUnlock()
	object.access.Store(1)
	cache.evict()
	var bytes, count int64
	if err = cache.db.QueryRow("SELECT COALESCE(SUM(byte_size),0),COUNT(*) FROM native_cache_objects").Scan(&bytes, &count); err != nil {
		t.Fatal(err)
	}
	if bytes > diskBytes*4/5 || count > diskObjects*4/5 {
		t.Fatalf("quota not reclaimed: %d bytes, %d objects", bytes, count)
	}
	buffer := make([]byte, 16)
	if _, err = view.Files[0].ReadAt(buffer, int64(view.Entries[0].Offset)); err != nil {
		t.Fatal("eviction broke open FD", err)
	}
	recent, err := other.Load([]Query{{"group", "recent"}})
	if err != nil {
		t.Fatal(err)
	}
	defer recent.Close()
	if f.read(recent, 0) != "keep" {
		t.Fatal("eviction discarded recent other-container content")
	}
}

func TestConcurrentGlobalEvictionClaimsEachObjectOnce(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	f.seedDiskObjects("old", 257)
	var stores []*Store
	for i := 0; i < 8; i++ {
		stores = append(stores, f.open(fmt.Sprintf("evictor-%d", i)))
	}
	start := make(chan struct{})
	var workers sync.WaitGroup
	for _, s := range stores {
		workers.Go(func() {
			<-start
			s.evict()
		})
	}
	close(start)
	workers.Wait()
	var bytes, count int64
	if err := stores[0].db.QueryRow("SELECT COALESCE(SUM(byte_size),0),COUNT(*) FROM native_cache_objects").Scan(&bytes, &count); err != nil {
		t.Fatal(err)
	}
	target := int64(diskBytes * 4 / 5)
	if bytes > target || bytes < target-MaximumBytes {
		t.Fatalf("concurrent reclamation drifted from budget: %d bytes, %d objects", bytes, count)
	}
	files := 0
	if err := filepath.WalkDir(stores[0].root, func(path string, entry os.DirEntry, err error) error {
		if err == nil && !entry.IsDir() {
			files++
		}
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if int64(files) != count {
		t.Fatalf("persistent rows and files differ: %d rows, %d files", count, files)
	}
}
