//go:build linux || android

package decorfs

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func TestL2SCrashAfterRenameSubprocess(t *testing.T) {
	dataDir := os.Getenv("DECORFS_L2S_CRASH_DATA")
	if dataDir == "" {
		return
	}
	rootDir := os.Getenv("DECORFS_L2S_CRASH_ROOT")
	oldName := os.Getenv("DECORFS_L2S_CRASH_NAME")
	fs, err := OpenHost(dataDir)
	if err != nil {
		t.Fatal(err)
	}
	fd, err := unix.Open(rootDir, unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	root, err := fs.importRoot(fd, false)
	if err != nil {
		t.Fatal(err)
	}
	original, err := root.Lookup(oldName)
	if err != nil {
		t.Fatal(err)
	}
	fs.onL2S = func(point string) {
		if point == "after-rename" {
			// Simulate abrupt SIGKILL immediately after Renameat2 and before Symlinkat.
			os.Exit(99)
		}
	}
	releaseConvert, err := fs.lockL2SConvert()
	if err != nil {
		t.Fatal(err)
	}
	defer releaseConvert()
	unlock, err := fs.lockFiles(true, root, original)
	if err != nil {
		t.Fatal(err)
	}
	defer unlock()
	origin := nameRef{parent: root, name: oldName}
	_, _ = root.convertLinkLocked(original, &origin, "alias-never-created")
	t.Fatal("expected subprocess to exit inside after-rename hook")
}

func runL2SCrashAfterRename(t *testing.T, dataDir, rootDir, oldName string) {
	t.Helper()
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	cmd := exec.CommandContext(ctx, executable, "-test.run=^TestL2SCrashAfterRenameSubprocess$", "-test.count=1")
	cmd.Env = append(os.Environ(),
		"DECORFS_L2S_CRASH_DATA="+dataDir,
		"DECORFS_L2S_CRASH_ROOT="+rootDir,
		"DECORFS_L2S_CRASH_NAME="+oldName,
	)
	output, err := cmd.CombinedOutput()
	var exitErr *exec.ExitError
	if !errors.As(err, &exitErr) || exitErr.ExitCode() != 99 {
		t.Fatalf("crash subprocess exit = %v, want code 99; output:\n%s", err, output)
	}
}

func TestL2SConvertCrashAfterRenameRecoversOnOpenAndScrub(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	const oldName = "precious\nfile"
	const payload = "never lose me across crash"
	victimPath := filepath.Join(root, oldName)
	if err := os.WriteFile(victimPath, []byte(payload), 0o640); err != nil {
		t.Fatal(err)
	}
	var before unix.Stat_t
	if err := unix.Lstat(victimPath, &before); err != nil {
		t.Fatal(err)
	}

	runL2SCrashAfterRename(t, data, root, oldName)

	// Verify exact mid-crash state: oldName vanished, intent + body exist on disk.
	if _, err := os.Lstat(victimPath); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("victim unexpectedly present right after crash: %v", err)
	}
	intentPath := filepath.Join(data, "decorfs", "l2s.intent")
	intentBytes, err := os.ReadFile(intentPath)
	if err != nil {
		t.Fatalf("l2s.intent missing after crash: %v", err)
	}
	intent, ok := decodeL2SIntent(intentBytes)
	if !ok {
		t.Fatal("l2s.intent failed decode/CRC")
	}
	if _, err := os.Lstat(intent.bodyPath); err != nil {
		t.Fatalf("bodyPath missing after crash: %v", err)
	}

	// OpenHost runs quickScrub(true) and restores bodyPath -> oldName.
	reopened, err := OpenHost(data)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reopened.Close() }()

	if _, err := os.Lstat(intentPath); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("l2s.intent remained after OpenHost recovery: %v", err)
	}
	if _, err := os.Lstat(intent.bodyPath); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("bodyPath remained in bucket after recovery: %v", err)
	}
	if reopened.store.state.l2sConverting() != 0 {
		t.Fatal("l2sConverting remained set after recovery")
	}
	if !reopened.NeedsScrub(24 * time.Hour) {
		t.Fatal("NeedsScrub should be true after l2s crash recovery")
	}
	var after unix.Stat_t
	if err := unix.Lstat(victimPath, &after); err != nil {
		t.Fatalf("victim not restored: %v", err)
	}
	if after.Mode&unix.S_IFMT != unix.S_IFREG || after.Dev != before.Dev || after.Ino != before.Ino {
		t.Fatalf("restored victim identity changed: got (%d,%d,%#o) want (%d,%d,%#o)",
			after.Dev, after.Ino, after.Mode, before.Dev, before.Ino, before.Mode)
	}
	gotContent, err := os.ReadFile(victimPath)
	if err != nil || string(gotContent) != payload {
		t.Fatalf("restored content = %q err=%v, want %q", gotContent, err, payload)
	}

	// Full Scrub must preserve the restored file and remove zero orphan bodies.
	report, err := reopened.Scrub(root)
	if err != nil {
		t.Fatalf("Scrub after recovery: %v", err)
	}
	if report.RemovedOrphanBodies != 0 {
		t.Fatalf("RemovedOrphanBodies = %d, want 0", report.RemovedOrphanBodies)
	}
	if gotContent, err := os.ReadFile(victimPath); err != nil || string(gotContent) != payload {
		t.Fatalf("content after Scrub = %q err=%v, want %q", gotContent, err, payload)
	}
}

func stageL2SIntentAndMove(t *testing.T, fs *Host, parent, victim *HostFile, oldName string) string {
	t.Helper()
	object, err := newObjectID()
	if err != nil {
		t.Fatal(err)
	}
	bodyPath := fs.body(linkCount{id: victim.id, object: object})
	if err := fs.writeL2SIntent(l2sIntent{
		parentID:   parent.id,
		bodyID:     victim.id,
		parentPath: parent.locator(),
		oldName:    oldName,
		bodyPath:   bodyPath,
	}); err != nil {
		t.Fatal(err)
	}
	if err := unix.Renameat2(parent.FD(), oldName, unix.AT_FDCWD, bodyPath, unix.RENAME_NOREPLACE); err != nil {
		t.Fatal(err)
	}
	return bodyPath
}

func TestL2SIntentPowerLossDirectScrub(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	fs, err := OpenHost(data)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = fs.Close() }()

	victimPath := filepath.Join(root, "powerloss")
	if err := os.WriteFile(victimPath, []byte("durable"), 0o600); err != nil {
		t.Fatal(err)
	}
	var before unix.Stat_t
	if err := unix.Lstat(victimPath, &before); err != nil {
		t.Fatal(err)
	}
	parent, err := fs.Resolve(root, false)
	if err != nil {
		t.Fatal(err)
	}
	defer parent.Close()
	victim, err := parent.Lookup("powerloss")
	if err != nil {
		t.Fatal(err)
	}
	defer victim.Close()

	// Simulate power loss after fsync(l2s.intent) + Renameat2 where state
	// page did not flush l2sConverting=1 to disk.
	bodyPath := stageL2SIntentAndMove(t, fs, parent, victim, "powerloss")
	if fs.store.state.l2sConverting() != 0 {
		t.Fatal("expected l2sConverting==0 to simulate unflushed state page")
	}

	// Even direct scrubBucketBodiesLocked must refuse to delete bodyPath while l2s.intent exists.
	var dryReport ScrubReport
	dryScan := &scrubScan{aliasCounts: map[fileID]uint32{}}
	if err := fs.scrubBucketBodiesLocked(victim.id.bucket(), dryScan, &dryReport); err != nil {
		t.Fatal(err)
	}
	if dryReport.RemovedOrphanBodies != 0 {
		t.Fatalf("scrubBucketBodiesLocked deleted protected body while l2s.intent existed")
	}
	if _, err := os.Lstat(bodyPath); err != nil {
		t.Fatalf("protected body vanished: %v", err)
	}

	// Full Scrub recovers bodyPath -> oldName before pruning and removes zero orphans.
	report, err := fs.Scrub(root)
	if err != nil {
		t.Fatalf("Scrub: %v", err)
	}
	if report.RecoveredL2SIntents != 1 || report.RemovedOrphanBodies != 0 {
		t.Fatalf("report = %+v, want RecoveredL2SIntents=1 RemovedOrphanBodies=0", report)
	}
	var after unix.Stat_t
	if err := unix.Lstat(victimPath, &after); err != nil {
		t.Fatalf("victim not restored by Scrub: %v", err)
	}
	if after.Dev != before.Dev || after.Ino != before.Ino {
		t.Fatalf("inode changed: got (%d,%d) want (%d,%d)", after.Dev, after.Ino, before.Dev, before.Ino)
	}
	if data, err := os.ReadFile(victimPath); err != nil || string(data) != "durable" {
		t.Fatalf("content = %q err=%v", data, err)
	}
}

func TestL2SIntentCrashAfterSymlinkPreservesAlias(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	var f fixture
	f.open(t, data, root)
	victimPath := filepath.Join(root, "symlinked")
	if err := os.WriteFile(victimPath, []byte("keep-alias"), 0o600); err != nil {
		t.Fatal(err)
	}
	victim := f.lookup("symlinked")
	bodyPath := stageL2SIntentAndMove(t, f.fs, f.root, victim, "symlinked")
	if err := unix.Symlinkat(bodyPath, f.root.FD(), "symlinked"); err != nil {
		t.Fatal(err)
	}
	f.fs.store.state.setL2SConverting(1)

	report, err := f.fs.Scrub(root)
	if err != nil {
		t.Fatalf("Scrub: %v", err)
	}
	if report.RecoveredL2SIntents != 0 || report.RemovedOrphanBodies != 0 || report.RepairedLinks < 1 {
		t.Fatalf("report = %+v, want RecoveredL2SIntents=0 RemovedOrphanBodies=0 RepairedLinks>=1", report)
	}
	if f.fs.hasL2SIntent() {
		t.Fatal("stale l2s.intent remained after Scrub")
	}
	if stat := f.stat(victim); stat.Nlink != 1 {
		t.Fatalf("repaired Nlink = %d, want 1", stat.Nlink)
	}
	if got, err := os.ReadFile(victimPath); err != nil || string(got) != "keep-alias" {
		t.Fatalf("symlinked content = %q err=%v", got, err)
	}
}

func TestL2SIntentRestrictedParentCrashAfterRename(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	victimPath := filepath.Join(root, "locked-dir-file")
	if err := os.WriteFile(victimPath, []byte("secret"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(root, 0o000); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(root, 0o700) })

	runL2SCrashAfterRename(t, data, root, "locked-dir-file")

	reopened, err := OpenHost(data)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reopened.Close() }()

	if reopened.hasL2SIntent() {
		t.Fatal("l2s.intent not cleared after restricted-parent recovery")
	}
	dirInfo, err := os.Stat(root)
	if err != nil || dirInfo.Mode().Perm() != 0 {
		t.Fatalf("restricted parent mode not preserved: info=%v err=%v", dirInfo, err)
	}
	if err := os.Chmod(root, 0o700); err != nil {
		t.Fatal(err)
	}
	if got, err := os.ReadFile(victimPath); err != nil || string(got) != "secret" {
		t.Fatalf("restored file in restricted dir = %q err=%v", got, err)
	}
}

func TestL2SIntentRecoveredByLivePeerAndCorruptIntentCleaned(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	var peer fixture
	peer.open(t, data, root)
	victimPath := filepath.Join(root, "peer-victim")
	if err := os.WriteFile(victimPath, []byte("peer-data"), 0o600); err != nil {
		t.Fatal(err)
	}

	runL2SCrashAfterRename(t, data, root, "peer-victim")

	// Live peer's waitL2SConvert recovers bodyPath -> victim before Rename runs.
	if err := peer.root.Rename("peer-victim", peer.root, "peer-renamed", 0); err != nil {
		t.Fatalf("live peer Rename after converter crash: %v", err)
	}
	if peer.fs.hasL2SIntent() || peer.fs.store.state.l2sConverting() != 0 {
		t.Fatal("live peer waitL2SConvert did not clear intent/converting state")
	}
	if got, err := os.ReadFile(filepath.Join(root, "peer-renamed")); err != nil || string(got) != "peer-data" {
		t.Fatalf("renamed content = %q err=%v", got, err)
	}

	// Corrupt/truncated l2s.intent (crash mid-write before Renameat2) is cleaned safely.
	if err := os.WriteFile(peer.fs.l2sIntentPath(), []byte("truncated"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := peer.fs.Scrub(root); err != nil {
		t.Fatalf("Scrub with corrupt intent: %v", err)
	}
	if peer.fs.hasL2SIntent() {
		t.Fatal("corrupt l2s.intent remained after Scrub")
	}
}

func TestL2SIntentStaleAfterCommittedLinkAndUnlinkDoesNotResurrect(t *testing.T) {
	data, root := t.TempDir(), t.TempDir()
	var f fixture
	f.open(t, data, root)
	oldPath := filepath.Join(root, "orig")
	aliasPath := filepath.Join(root, "alias")
	if err := os.WriteFile(oldPath, []byte("surviving-alias"), 0o600); err != nil {
		t.Fatal(err)
	}
	orig := f.lookup("orig")
	alias, err := f.convert(orig, "orig", "alias")
	if err != nil {
		t.Fatal(err)
	}
	defer alias.Close()
	row, found, err := f.fs.store.findLink(orig.id)
	if err != nil || !found {
		t.Fatalf("committed link missing: found=%v err=%v", found, err)
	}
	if err := f.root.Unlink("orig", 0); err != nil {
		t.Fatal(err)
	}
	// Simulate cross-directory power-loss reordering leaving stale l2s.intent
	// on disk after Unlink("orig") committed while "alias" still holds bodyPath.
	if err := f.fs.writeL2SIntent(l2sIntent{
		parentID:   f.root.id,
		bodyID:     orig.id,
		parentPath: f.root.locator(),
		oldName:    "orig",
		bodyPath:   f.fs.body(row),
	}); err != nil {
		t.Fatal(err)
	}

	report, err := f.fs.Scrub(root)
	if err != nil {
		t.Fatalf("Scrub: %v", err)
	}
	if report.RecoveredL2SIntents != 0 || report.RemovedOrphanBodies != 0 {
		t.Fatalf("report = %+v, want RecoveredL2SIntents=0 RemovedOrphanBodies=0", report)
	}
	if f.fs.hasL2SIntent() {
		t.Fatal("stale l2s.intent remained after Scrub")
	}
	if _, err := os.Lstat(oldPath); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("unlinked oldName was resurrected: %v", err)
	}
	if stat := f.stat(alias); stat.Nlink != 1 {
		t.Fatalf("surviving alias Nlink = %d, want 1", stat.Nlink)
	}
	if got, err := os.ReadFile(aliasPath); err != nil || string(got) != "surviving-alias" {
		t.Fatalf("surviving alias content = %q err=%v", got, err)
	}
}
