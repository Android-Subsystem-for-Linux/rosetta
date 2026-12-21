//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"slices"
	"testing"

	"golang.org/x/sys/unix"
)

func TestPrivilegeClearingPreservesCurrentPermissionBits(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	file := f.lookup("file")
	if err := file.Chmod(0o6754); err != nil {
		t.Fatal(err)
	}
	caps := testCapValue()
	if err := file.SetXattr(xattrSecurityCapability, caps, 0); err != nil {
		t.Fatal(err)
	}
	if err := file.SetXattr("user.kept", "value", 0); err != nil {
		t.Fatal(err)
	}
	// Mode is not requested, so its stale value must not replace current bits.
	change := SetStatOptions{Mask: SetStatUID, UID: 42, Mode: 0o600}
	if failed, err := file.SetStat(&change, true); failed != 0 || err != nil {
		t.Fatalf("setstat failed=%#x: %v", failed, err)
	}
	if change.Mask&SetStatMode == 0 || change.Mode&0o7777 != 0o754 {
		t.Fatalf("setstat did not report cleared mode: mask=%#x mode=%#o", change.Mask, change.Mode)
	}
	if got := f.stat(file); got.Mode&0o7777 != 0o754 || got.Uid != 42 {
		t.Fatalf("privilege clearing changed ordinary permissions: mode=%#o uid=%d", got.Mode, got.Uid)
	}
	if names, err := file.ListXattr(0); err != nil || !slices.Equal(names, []string{"user.kept"}) {
		t.Fatalf("xattrs after chown: %v, err=%v", names, err)
	}
}

func TestSetStatTruncateClearsPrivilegesAndPreservesTimeSentinels(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "file"), []byte("payload"), 0o600); err != nil {
		t.Fatal(err)
	}
	file := f.lookup("file")
	if err := file.Chmod(0o4755); err != nil {
		t.Fatal(err)
	}
	opts := SetStatOptions{Mask: SetStatSize, Size: 2}
	if failed, err := file.SetStat(&opts, true); failed != 0 || err != nil {
		t.Fatalf("truncate failed=%#x: %v", failed, err)
	}
	if opts.Mask&SetStatMode == 0 || opts.Mode&0o7777 != 0o755 {
		t.Fatalf("truncate did not propagate SetStatMode: mask=%#x mode=%#o", opts.Mask, opts.Mode)
	}
	if got := f.stat(file); got.Size != 2 || got.Mode&0o7777 != 0o755 {
		t.Fatalf("stat after truncate: size=%d mode=%#o", got.Size, got.Mode)
	}

	// Set explicit mtime while leaving atime untouched via UTIME_OMIT.
	before := f.stat(file)
	wantMtime := unix.Timespec{Sec: 1700000000, Nsec: 123456000}
	timeOpts := SetStatOptions{
		Mask:  SetStatAtime | SetStatMtime,
		Atime: unix.Timespec{Nsec: unix.UTIME_OMIT},
		Mtime: wantMtime,
	}
	if failed, err := file.SetStat(&timeOpts, false); failed != 0 || err != nil {
		t.Fatalf("set times failed=%#x: %v", failed, err)
	}
	after := f.stat(file)
	if after.Mtime.Sec != wantMtime.Sec || int64(after.Mtime.Nsec) != wantMtime.Nsec {
		t.Fatalf("mtime=%+v, want %+v", after.Mtime, wantMtime)
	}
	if after.Atime != before.Atime {
		t.Fatalf("atime changed despite UTIME_OMIT: got %+v, want %+v", after.Atime, before.Atime)
	}
}

func TestSetStatTimesOnUnlinkedAndRestrictedSymlink(t *testing.T) {
	var f fixture
	f.open(t, t.TempDir(), t.TempDir())

	// 1. Setting timestamps on an unlinked symlink must return ENOENT and never
	// touch an unrelated file named "<link> (deleted)".
	if err := os.Symlink("target", filepath.Join(f.path, "ephemeral")); err != nil {
		t.Fatal(err)
	}
	decoy := filepath.Join(f.path, "ephemeral (deleted)")
	if err := os.WriteFile(decoy, []byte("decoy"), 0o600); err != nil {
		t.Fatal(err)
	}
	decoyBefore, err := os.Lstat(decoy)
	if err != nil {
		t.Fatal(err)
	}
	link := f.lookup("ephemeral")
	if err := f.root.Unlink("ephemeral", 0); err != nil {
		t.Fatal(err)
	}
	opts := SetStatOptions{
		Mask:  SetStatMtime,
		Mtime: unix.Timespec{Sec: 1700000123, Nsec: 0},
	}
	if _, err := link.SetStat(&opts, false); err != unix.ENOENT {
		t.Fatalf("SetStat mtime on unlinked symlink = %v, want ENOENT", err)
	}
	decoyAfter, err := os.Lstat(decoy)
	if err != nil {
		t.Fatal(err)
	}
	if !decoyAfter.ModTime().Equal(decoyBefore.ModTime()) {
		t.Fatalf("decoy file mtime was modified by unlinked symlink SetStat")
	}

	// 2. Setting timestamps on a symlink inside a restricted (0000) directory must succeed.
	restrictedDir := filepath.Join(f.path, "restricted")
	if err := os.Mkdir(restrictedDir, 0o700); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(restrictedDir, 0o700) })
	if err := os.Symlink("dest", filepath.Join(restrictedDir, "sym")); err != nil {
		t.Fatal(err)
	}
	dir := f.lookup("restricted")
	sym, err := dir.Lookup("sym")
	if err != nil {
		t.Fatal(err)
	}
	defer sym.Close()
	if err := dir.Chmod(0); err != nil {
		t.Fatal(err)
	}
	wantMtime := unix.Timespec{Sec: 1700000456, Nsec: 789000}
	symOpts := SetStatOptions{Mask: SetStatMtime, Mtime: wantMtime}
	if failed, err := sym.SetStat(&symOpts, false); failed != 0 || err != nil {
		t.Fatalf("SetStat mtime on symlink in 0000 dir failed=%#x err=%v", failed, err)
	}
	afterSym := f.stat(sym)
	if afterSym.Mtime.Sec != wantMtime.Sec || int64(afterSym.Mtime.Nsec) != wantMtime.Nsec {
		t.Fatalf("symlink mtime = %+v, want %+v", afterSym.Mtime, wantMtime)
	}
}
