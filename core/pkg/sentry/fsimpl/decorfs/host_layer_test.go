//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"slices"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

func (f *fixture) exists(name string) bool {
	f.t.Helper()
	_, err := os.Lstat(filepath.Join(f.path, name))
	if err != nil && !os.IsNotExist(err) {
		f.t.Fatal(err)
	}
	return err == nil
}

func TestLayerPresentsOCIWhiteoutFormat(t *testing.T) {
	data, path := t.TempDir(), t.TempDir()
	for name, body := range map[string]string{"kept": "data", ".wh.gone": "", ".wh.kept": ""} {
		if err := os.WriteFile(filepath.Join(path, name), []byte(body), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.MkdirAll(filepath.Join(path, "opaque"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(path, "opaque", opaqueMarker), nil, 0o700); err != nil {
		t.Fatal(err)
	}
	var f fixture
	f.open(t, data, path)
	f.root.layer = true

	if stat := f.stat(f.lookup("gone")); stat.Mode&unix.S_IFMT != unix.S_IFCHR || stat.Rdev_major != 0 || stat.Rdev_minor != 0 {
		t.Fatalf("whiteout stat: mode=%#o rdev=%d:%d", stat.Mode, stat.Rdev_major, stat.Rdev_minor)
	}
	if stat := f.stat(f.lookup("kept")); stat.Mode&unix.S_IFMT != unix.S_IFREG {
		t.Fatalf("a real entry must shadow its whiteout: mode=%#o", stat.Mode)
	}
	if _, err := f.root.Lookup(".wh.gone"); err != unix.ENOENT {
		t.Fatalf("layer metadata visible by name: %v", err)
	}
	entries, err := f.readDir(f.root)
	if err != nil {
		t.Fatal(err)
	}
	listed := map[string]uint8{}
	for _, e := range entries {
		listed[e.Name] = e.Type
	}
	want := map[string]uint8{"kept": linux.DT_REG, "gone": linux.DT_CHR, "opaque": linux.DT_DIR}
	if len(listed) != len(want) {
		t.Fatalf("entries: %v", listed)
	}
	for name, typ := range want {
		if listed[name] != typ {
			t.Fatalf("entries: %v", listed)
		}
	}

	opaque := f.lookup("opaque")
	if value, err := opaque.GetXattr(opaqueXattr, 0); err != nil || value != "y" {
		t.Fatalf("opaque xattr: %q %v", value, err)
	}
	if names, err := opaque.ListXattr(0); err != nil || !slices.Contains(names, opaqueXattr) {
		t.Fatalf("listed xattrs: %v %v", names, err)
	}
	if err := opaque.RemoveXattr(opaqueXattr); err != nil || f.exists("opaque/"+opaqueMarker) {
		t.Fatalf("remove opaque: %v", err)
	}
	if err := opaque.SetXattr(opaqueXattr, "y", unix.XATTR_CREATE); err != nil || !f.exists("opaque/"+opaqueMarker) {
		t.Fatalf("set opaque: %v", err)
	}
	if err := f.root.Unlink("opaque", unix.AT_REMOVEDIR); err != nil || f.exists("opaque") {
		t.Fatalf("rmdir of a directory holding only its marker: %v", err)
	}

	created, err := f.root.Mknod("new", linux.ModeCharacterDevice, 0, 0, 0, 0)
	if err != nil {
		t.Fatal(err)
	}
	created.Close()
	if !f.exists(".wh.new") || f.exists("new") {
		t.Fatal("whiteout is not stored as a .wh. file")
	}
	if stat := f.stat(f.lookup("new")); stat.Mode&unix.S_IFMT != unix.S_IFCHR {
		t.Fatalf("created whiteout: mode=%#o", stat.Mode)
	}
	if err := f.root.Unlink("new", 0); err != nil || f.exists(".wh.new") {
		t.Fatalf("unlink whiteout: %v", err)
	}
	if err := f.root.Rename("kept", f.root, "gone", 0); err != nil {
		t.Fatal(err)
	}
	if !f.exists("gone") || f.exists(".wh.gone") {
		t.Fatal("rename did not replace the whiteout")
	}
	if _, _, err := f.root.Create(".wh.x", unix.O_WRONLY, 0o644, 0, 0); err != unix.EINVAL {
		t.Fatalf("created a reserved name: %v", err)
	}

	var host unix.Statfs_t
	if err := unix.Statfs(path, &host); err != nil {
		t.Fatal(err)
	}
	if statFS, err := f.root.StatFS(); err != nil || statFS.NameLength != uint64(host.Namelen)-4 {
		t.Fatalf("name length: %d host=%d err=%v", statFS.NameLength, host.Namelen, err)
	}
}
