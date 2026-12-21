//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func TestQuickScrubSettlesLeasesTempTablesAndDAC(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	restricted := filepath.Join(root, "secret")
	if err := os.WriteFile(restricted, []byte("data"), 0o000); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(restricted, 0o600) })

	fs, err := OpenHost(data)
	if err != nil {
		t.Fatal(err)
	}
	file, err := fs.Resolve(restricted, false)
	if err != nil {
		t.Fatal(err)
	}
	bucket := file.id.bucket()

	// Simulate a process killed mid-DAC-widening and mid-table-rewrite.
	if err := os.Chmod(restricted, 0o400); err != nil {
		t.Fatal(err)
	}
	if err := fs.writeDACRecords(bucket, []dacRecord{{id: file.id, added: unix.S_IRUSR, path: restricted}}); err != nil {
		t.Fatal(err)
	}
	tempTable := fs.store.tables[bucket].path + ".new"
	if err := os.WriteFile(tempTable, []byte("partial"), 0o600); err != nil {
		t.Fatal(err)
	}
	fs.store.state.enterWrite(bucket)
	fs.store.state.setL2SConverting(1)
	file.Close()
	if err := fs.Close(); err != nil {
		t.Fatal(err)
	}

	reopened, err := OpenHost(data)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reopened.Close() }()

	if reopened.store.state.lease(bucket)&1 != 0 {
		t.Fatalf("odd lease was not settled on OpenHost: %d", reopened.store.state.lease(bucket))
	}
	if reopened.store.state.l2sConverting() != 0 {
		t.Fatal("stuck l2sConverting flag was not cleared on OpenHost")
	}
	if _, err := os.Stat(tempTable); !os.IsNotExist(err) {
		t.Fatalf("leftover m.new remained: %v", err)
	}
	if reopened.store.state.anyDACPending() {
		t.Fatal("dacPending remained set after quickScrub")
	}
	info, err := os.Stat(restricted)
	if err != nil || info.Mode().Perm() != 0 {
		t.Fatalf("DAC mode not restored: info=%v err=%v", info, err)
	}
	if !reopened.NeedsScrub(24 * time.Hour) {
		t.Fatal("recoveredDirty should request a full Scrub")
	}
}

func TestScrubRepairsOrphansLinksSlotsCapabilitiesAndCompacts(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	var f fixture
	f.open(t, data, root)

	// 1. Live file with custom owner + security.capability.
	capVal := testCapValue()
	liveFile, liveFD, err := f.root.Create("live", unix.O_RDWR, 0o600, 100, 200)
	if err != nil {
		t.Fatal(err)
	}
	_ = unix.Close(liveFD)
	defer liveFile.Close()
	if err := liveFile.SetXattr(xattrSecurityCapability, capVal, 0); err != nil {
		t.Fatal(err)
	}

	// 2. Dead slots from unlinked files with custom owners (and enough churn to trigger compaction).
	for i := range 80 {
		name := "ephemeral-" + string(rune('a'+i%26)) + string(rune('0'+i/26))
		tmp, fd, err := f.root.Create(name, unix.O_RDWR, 0o600, 42, 43)
		if err != nil {
			t.Fatal(err)
		}
		_ = unix.Close(fd)
		tmp.Close()
		if err := f.root.Unlink(name, 0); err != nil {
			t.Fatal(err)
		}
	}

	// 3. Managed l2s file whose link count drifted high (simulating crash between unlink and changeLink).
	if err := os.WriteFile(filepath.Join(root, "drifted"), []byte("hello"), 0o600); err != nil {
		t.Fatal(err)
	}
	drifted := f.lookup("drifted")
	alias, err := f.convert(drifted, "drifted", "drifted-alias")
	if err != nil {
		t.Fatal(err)
	}
	alias.Close()
	if err := os.Remove(filepath.Join(root, "drifted-alias")); err != nil {
		t.Fatal(err)
	}

	// 4. Managed l2s file whose aliases were all removed directly (orphaned backing body).
	if err := os.WriteFile(filepath.Join(root, "orphan"), []byte("bye"), 0o600); err != nil {
		t.Fatal(err)
	}
	orphan := f.lookup("orphan")
	orphanAlias, err := f.convert(orphan, "orphan", "orphan-alias")
	if err != nil {
		t.Fatal(err)
	}
	orphanAlias.Close()
	orphanRow, found, err := f.fs.store.findLink(orphan.id)
	if err != nil || !found {
		t.Fatalf("orphan row missing: found=%v err=%v", found, err)
	}
	orphanBody := f.fs.body(orphanRow)
	if err := os.Remove(filepath.Join(root, "orphan")); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(filepath.Join(root, "orphan-alias")); err != nil {
		t.Fatal(err)
	}

	// 5. Managed l2s file whose link slot was lost (simulating crash after symlinkat before insertLink).
	if err := os.WriteFile(filepath.Join(root, "missing-slot"), []byte("recover"), 0o600); err != nil {
		t.Fatal(err)
	}
	missingSlot := f.lookup("missing-slot")
	msAlias, err := f.convert(missingSlot, "missing-slot", "missing-slot-alias")
	if err != nil {
		t.Fatal(err)
	}
	msAlias.Close()
	unlockMS, err := f.fs.lockFiles(true, missingSlot)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.fs.store.table(missingSlot.id).put(missingSlot.id, metaSlot{}, nil, true); err != nil {
		unlockMS()
		t.Fatal(err)
	}
	unlockMS()

	// 6. Corrupt global capability count to verify Scrub recounts accurately.
	f.fs.store.state.setCapTotal(99)
	f.fs.store.state.setBucketCap(liveFile.id.bucket(), 77)

	report, err := f.fs.Scrub(root)
	if err != nil {
		t.Fatalf("Scrub: %v", err)
	}
	if report.RemovedOrphanBodies != 1 {
		t.Fatalf("RemovedOrphanBodies=%d, want 1", report.RemovedOrphanBodies)
	}
	if report.RepairedLinks < 2 {
		t.Fatalf("RepairedLinks=%d, want >= 2 (drifted + missing-slot)", report.RepairedLinks)
	}
	if report.PrunedSlots < 80 {
		t.Fatalf("PrunedSlots=%d, want >= 80", report.PrunedSlots)
	}
	if report.CompactedBuckets == 0 {
		t.Fatal("expected at least one bucket compacted")
	}
	if report.CapabilityCount != 1 || f.fs.store.state.capTotal() != 1 || f.fs.store.state.bucketCap(liveFile.id.bucket()) != 1 {
		t.Fatalf("CapabilityCount=%d total=%d bucket=%d, want 1",
			report.CapabilityCount, f.fs.store.state.capTotal(), f.fs.store.state.bucketCap(liveFile.id.bucket()))
	}

	if _, err := os.Lstat(orphanBody); !os.IsNotExist(err) {
		t.Fatalf("orphan body was not removed: %v", err)
	}
	if stat := f.stat(drifted); stat.Nlink != 1 {
		t.Fatalf("drifted link count=%d, want 1", stat.Nlink)
	}
	if stat := f.stat(missingSlot); stat.Nlink != 2 {
		t.Fatalf("missing-slot link count=%d, want 2", stat.Nlink)
	}
	if stat := f.stat(liveFile); stat.Uid != 100 || stat.Gid != 200 {
		t.Fatalf("live file owner damaged: %+v", stat)
	}
	if got, err := liveFile.GetXattr(xattrSecurityCapability, 0); err != nil || got != capVal {
		t.Fatalf("live file capability damaged: %q %v", got, err)
	}
	if f.fs.NeedsScrub(24 * time.Hour) {
		t.Fatal("NeedsScrub should be false immediately after clean Scrub")
	}
}

func TestScrubPreservesOpenUnlinkedMetadataAndConcurrentNeedsScrub(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	var f fixture
	f.open(t, data, root)

	openUnlinked, dataFD, err := f.root.Create("unlinked-but-open", unix.O_RDWR, 0o600, 123, 456)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(dataFD) }()
	if err := openUnlinked.SetXattr("user.alive", "yes", 0); err != nil {
		openUnlinked.Close()
		t.Fatal(err)
	}
	if err := f.root.Unlink("unlinked-but-open", 0); err != nil {
		openUnlinked.Close()
		t.Fatal(err)
	}

	// Exercise NeedsScrub concurrently with Scrub to verify recoveredDirty is race-free.
	f.fs.recoveredDirty.Store(true)
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		for range 50 {
			_ = f.fs.NeedsScrub(time.Hour)
		}
	}()
	if _, err := f.fs.Scrub(root); err != nil {
		openUnlinked.Close()
		t.Fatalf("Scrub with open unlinked file: %v", err)
	}
	wg.Wait()

	// Metadata of the still-open unlinked HostFile must survive Scrub intact.
	if st := f.stat(openUnlinked); st.Uid != 123 || st.Gid != 456 {
		openUnlinked.Close()
		t.Fatalf("open-unlinked owner lost after Scrub: uid=%d gid=%d", st.Uid, st.Gid)
	}
	if val, err := openUnlinked.GetXattr("user.alive", 0); err != nil || val != "yes" {
		openUnlinked.Close()
		t.Fatalf("open-unlinked xattr lost after Scrub: val=%q err=%v", val, err)
	}

	// Once closed, a subsequent Scrub must prune the dead slot.
	openUnlinked.Close()
	report, err := f.fs.Scrub(root)
	if err != nil {
		t.Fatalf("post-close Scrub: %v", err)
	}
	if report.PrunedSlots == 0 {
		t.Fatal("expected dead slot of closed unlinked file to be pruned")
	}
}
