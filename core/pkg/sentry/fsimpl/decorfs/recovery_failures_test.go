//go:build linux || android

package decorfs

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"testing"

	"golang.org/x/sys/unix"
)

// arm installs a storage fault for the duration of one test. The hook is global
// because the storage layer has no per-open context; tests do not run in
// parallel.
func arm(t *testing.T, point string, err error, times int) {
	t.Helper()
	previous := tableFault
	tableFault = func(hit string) error {
		if hit != point || times == 0 {
			return nil
		}
		times--
		return err
	}
	t.Cleanup(func() { tableFault = previous })
}

func pendingTotal(f *fixture) int {
	total := 0
	for bucket := 0; bucket < bucketCount; bucket++ {
		total += int(f.fs.store.pending(uint8(bucket)))
	}
	return total
}

func stagedEntries(t *testing.T, path string) []string {
	t.Helper()
	entries, err := os.ReadDir(path)
	if err != nil {
		t.Fatal(err)
	}
	var staged []string
	for _, entry := range entries {
		if len(entry.Name()) > 7 && entry.Name()[:7] == ".decorfs-" {
			staged = append(staged, entry.Name())
		}
	}
	return staged
}

// A create that cannot record its decision must leave nothing behind: no staged
// node, no slot, no pending bucket.
func TestCreateFailsCleanlyWhenStorageFails(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	arm(t, "slot-write", unix.ENOSPC, 1)
	if _, _, err := f.root.Create("new", unix.O_RDWR, 0o600, 42, 43); err == nil {
		t.Fatal("create succeeded without storage")
	}
	if _, err := f.root.Lookup("new"); err != unix.ENOENT {
		t.Fatalf("failed create left a name: %v", err)
	}
	if staged := stagedEntries(t, f.path); len(staged) != 0 {
		t.Fatalf("staged entries retained: %v", staged)
	}
	if pending := pendingTotal(&f); pending != 0 {
		t.Fatalf("pending operations=%d", pending)
	}
}

// A conversion whose count write fails has already moved the body, so recovery
// finishes it: both names resolve and the count matches the names.
func TestConversionFailureLeavesConsistentState(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "a"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	original := f.lookup("a")
	arm(t, "slot-write", unix.ENOSPC, 1)
	if _, err := f.convert(original, "a", "b"); err == nil {
		t.Fatal("conversion succeeded without storage")
	}
	for _, name := range []string{"a", "b"} {
		file, err := f.root.Lookup(name)
		if err != nil {
			t.Fatalf("name %q lost: %v", name, err)
		}
		if file.id != original.id {
			t.Fatalf("name %q denotes another inode", name)
		}
		if nlink := f.stat(file).Nlink; nlink != 2 {
			t.Fatalf("name %q nlink=%d", name, nlink)
		}
		file.Close()
	}
	if pending := pendingTotal(&f); pending != 0 {
		t.Fatalf("pending operations=%d", pending)
	}
}

// Growth failure must not damage the table that is already published.
func TestGrowthFailureKeepsPublishedValues(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := f.root.SetXattr("user.kept", "value", 0); err != nil {
		t.Fatal(err)
	}
	arm(t, "rewrite", unix.ENOSPC, 1)
	blob := make([]byte, 60<<10)
	for index := range blob {
		blob[index] = byte(index)
	}
	var written []string
	failed := false
	for index := 0; index < 64; index++ {
		name := fmt.Sprintf("user.bulk-%d", index)
		if err := f.root.SetXattr(name, string(blob), 0); err != nil {
			failed = true
			break
		}
		written = append(written, name)
	}
	if !failed {
		t.Fatal("table growth never failed while the rewrite was failing")
	}
	if value, err := f.root.GetXattr("user.kept", 0); err != nil || value != "value" {
		t.Fatalf("published value lost: %q %v", value, err)
	}
	for _, name := range written {
		value, err := f.root.GetXattr(name, 0)
		if err != nil || len(value) != len(blob) || value != string(blob) {
			t.Fatalf("published blob %q lost: len=%d err=%v", name, len(value), err)
		}
	}
	tableFault = nil
	if err := f.root.SetXattr("user.after", string(blob), 0); err != nil {
		t.Fatalf("growth still failing: %v", err)
	}
	if value, err := f.root.GetXattr("user.after", 0); err != nil || value != string(blob) {
		t.Fatalf("value after recovery: len=%d err=%v", len(value), err)
	}
}

func TestInterruptedTablePublicationReopensCommittedPath(t *testing.T) {
	table, state := newTestTable(t, 7)
	id := testID(1)
	if err := table.put(id, metaSlot{flags: metaFlagUID, uid: 1}, nil, false); err != nil {
		t.Fatal(err)
	}
	previous := tableFault
	t.Cleanup(func() { tableFault = previous })
	tableFault = func(point string) error {
		if point != "rewrite" {
			return nil
		}
		// Let the kernel commit rename, then skip the publisher's remaining steps.
		if err := os.Rename(table.path+".new", table.path); err != nil {
			return err
		}
		return unix.EINTR
	}
	m := table.current()
	if err := table.rewrite(m.capacity, int64(len(m.data))); err != unix.EINTR {
		t.Fatalf("interrupted rewrite: %v", err)
	}
	peer := newBucketTable(table.dir, table.index, state)
	t.Cleanup(func() { _ = peer.close() })
	if err := peer.put(id, metaSlot{flags: metaFlagUID, uid: 2}, nil, false); err != nil {
		t.Fatal(err)
	}
	if got, found, err := table.slot(id); err != nil || !found || got.uid != 2 {
		t.Fatalf("peer update after interrupted publication: uid=%d found=%t err=%v", got.uid, found, err)
	}
}

// A decision that cannot be retired stays pending, and the next access to the
// bucket finishes it instead of leaving it forever.
func TestUnretiredDecisionIsDrainedOnNextAccess(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	var f fixture
	f.open(t, data, path)
	if err := os.WriteFile(filepath.Join(path, "a"), []byte("original"), 0o600); err != nil {
		t.Fatal(err)
	}
	original := f.lookup("a")
	alias, err := f.convert(original, "a", "b")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	// Fail only the retirement of the unlink decision.
	arm(t, "record-clear", unix.EIO, 1)
	if err := f.root.Unlink("b", 0); err == nil {
		t.Log("retirement failure surfaced only through the record")
	}
	if pending := pendingTotal(&f); pending == 0 {
		t.Fatal("unretired decision was discarded")
	}
	tableFault = nil
	var live fixture
	live.open(t, data, path)
	if _, err := live.root.Lookup("b"); err != unix.ENOENT {
		t.Fatalf("deleted name visible after drain: %v", err)
	}
	if pending := pendingTotal(&live); pending != 0 {
		t.Fatalf("pending operations after drain=%d", pending)
	}
	if nlink := live.stat(live.lookup("a")).Nlink; nlink != 1 {
		t.Fatalf("count after drain=%d, want 1", nlink)
	}
	if value, err := live.root.GetXattr("user.absent", 0); !errors.Is(err, unix.ENODATA) || value != "" {
		t.Fatalf("absent xattr: %q %v", value, err)
	}
}
