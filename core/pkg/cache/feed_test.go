package cache

import (
	"path/filepath"
	"testing"
)

func TestFeedFullReplyBoundaryRetryAndNewBaseline(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	s := f.open("container")
	feed := s.NewFeed()
	defer feed.Close()
	ledger := feed.Ledger()
	file := f.file("data")
	if _, err := s.Store([]StorageEntry{{"group", "a", 0, 4}, {"group", "b", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	if feed.Next() != nil {
		t.Fatal("increment sent before full reply")
	}
	feed.Activate(ledger.Revision)
	first := feed.Next()
	if first == nil || first.BaseRevision != ledger.Revision || len(first.Upsert) != 2 {
		t.Fatalf("changes were lost: %+v", first)
	}
	if feed.Next() != first {
		t.Fatal("unknown result replaced its original interval")
	}
	if _, err := s.Remove([]Key{{"group", "a"}}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Store([]StorageEntry{{"group", "c", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	// Pulling a newer full state while the old interval is in flight must
	// discard that old baseline, including any later acknowledgement.
	full := feed.Ledger()
	if len(full.Entries) != 2 {
		t.Fatalf("inconsistent full ledger: %+v", full)
	}
	feed.Acknowledge(first, first.Revision)
	if feed.Next() != nil {
		t.Fatal("old acknowledgement activated new full reply")
	}
	feed.Activate(full.Revision)
	if _, err := s.Store([]StorageEntry{{"group", "d", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	next := feed.Next()
	if next == nil || next.BaseRevision != full.Revision || len(next.Upsert) != 1 || next.Upsert[0].Key != "d" {
		t.Fatalf("old acknowledgement rewound the baseline: %+v", next)
	}
}
func TestFeedNetChangesAvailabilityAndPersistence(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	s := f.open("container")
	feed := s.NewFeed()
	defer feed.Close()
	base := feed.Ledger()
	feed.Activate(base.Revision)
	file := f.file("data")
	if _, err := s.Store([]StorageEntry{{"group", "temporary", 0, 4}, {"group", "kept", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Remove([]Key{{"group", "temporary"}}); err != nil {
		t.Fatal(err)
	}
	delta := feed.Next()
	if len(delta.Upsert) != 1 || delta.Upsert[0].Key != "kept" || len(delta.Removed) != 0 {
		t.Fatalf("net changes include transient entry: %+v", delta)
	}
	feed.Acknowledge(delta, delta.Revision)
	revision := s.Ledger().Revision
	f.rows(s, 1)
	if _, err := s.Store([]StorageEntry{{"group", "kept", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	reply, err := s.Load([]Query{{"group", "kept"}})
	if err != nil {
		t.Fatal(err)
	}
	reply.Close()
	if s.Ledger().Revision != revision || feed.Next() != nil {
		t.Fatal("persistence, touch or AlreadyPresent emitted directory change")
	}
	s.halt()
	delta = feed.Next()
	if delta == nil || delta.Available {
		t.Fatalf("unavailability not announced: %+v", delta)
	}
}
func TestFeedKeepsFollowingChangesWhileAwaitingReply(t *testing.T) {
	root := t.TempDir()
	f := fixture{t, root, filepath.Join(root, "rosetta.db")}
	s := f.open("container")
	feed := s.NewFeed()
	defer feed.Close()
	base := feed.Ledger()
	feed.Activate(base.Revision)
	file := f.file("data")
	if _, err := s.Store([]StorageEntry{{"g", "a", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	first := feed.Next()
	if _, err := s.Store([]StorageEntry{{"g", "b", 0, 4}, {"g", "c", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Remove([]Key{{"g", "a"}}); err != nil {
		t.Fatal(err)
	}
	feed.Acknowledge(first, first.Revision)
	next := feed.Next()
	if next.BaseRevision != first.Revision || len(next.Upsert) != 2 || len(next.Removed) != 1 || next.Removed[0].Key != "a" {
		t.Fatalf("changes during slow reply were lost: %+v", next)
	}
}

func TestSharedSnapshotStaysImmutableAcrossDirectoryChanges(t *testing.T) {
	f := fixture{t, t.TempDir(), ""}
	f.db = filepath.Join(f.root, "rosetta.db")
	s := f.open("snapshot")
	file := f.file("data")
	if _, err := s.Store([]StorageEntry{{"g", "a", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	a, b := s.NewFeed(), s.NewFeed()
	defer a.Close()
	defer b.Close()
	first, second := a.Ledger(), b.Ledger()
	if len(first.Entries) != 1 || &first.Entries[0] != &second.Entries[0] {
		t.Fatal("same revision copied full rows")
	}
	if _, err := s.Remove([]Key{{"g", "a"}}); err != nil {
		t.Fatal(err)
	}
	if len(s.Ledger().Entries) != 0 || first.Entries[0].Key != "a" {
		t.Fatal("new directory mutated an in-flight snapshot")
	}
}

func TestCancelledNetChangesDoNotSendAnEmptyUpdate(t *testing.T) {
	f := fixture{t, t.TempDir(), ""}
	f.db = filepath.Join(f.root, "rosetta.db")
	s := f.open("cancelled")
	feed := s.NewFeed()
	defer feed.Close()
	base := feed.Ledger()
	feed.Activate(base.Revision)
	file := f.file("data")
	if _, err := s.Store([]StorageEntry{{"g", "a", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Remove([]Key{{"g", "a"}}); err != nil {
		t.Fatal(err)
	}
	if delta := feed.Next(); delta != nil {
		t.Fatalf("empty update: %+v", delta)
	}
	if _, err := s.Store([]StorageEntry{{"g", "b", 0, 4}}, file); err != nil {
		t.Fatal(err)
	}
	delta := feed.Next()
	if delta == nil || delta.BaseRevision != base.Revision || len(delta.Upsert) != 1 || delta.Upsert[0].Key != "b" {
		t.Fatalf("skipping empty update lost the next interval: %+v", delta)
	}
}
