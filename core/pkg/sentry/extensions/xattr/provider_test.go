//go:build linux || android

package xattr

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/runsc/fsgofer"
)

func TestManagedAttributeLifecycle(t *testing.T) {
	root := t.TempDir()
	file, err := os.Create(filepath.Join(root, "sample"))
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	h := fsgofer.XattrHostFile{FD: int(file.Fd()), Path: file.Name()}
	p, err := Open(t.TempDir(), root)
	if err != nil {
		t.Fatal(err)
	}
	defer p.Close()
	name := "user.rosetta-test"
	if err := p.Set(h, name, "one", unix.XATTR_CREATE); err != nil {
		t.Fatal(err)
	}
	if err := p.Set(h, name, "duplicate", unix.XATTR_CREATE); !errors.Is(err, unix.EEXIST) {
		t.Fatalf("CREATE duplicate: %v", err)
	}
	var value []byte
	get := func(n uint32) []byte { value = make([]byte, n); return value }
	if n, err := p.Get(h, name, 0, get); err != nil || n != 3 || string(value) != "one" {
		t.Fatalf("Get = %q, %d, %v", value, n, err)
	}
	if err := p.Set(h, name, "two", unix.XATTR_REPLACE); err != nil {
		t.Fatal(err)
	}
	names, err := p.List(h, 0)
	if err != nil || !slices.Contains(names, name) {
		t.Fatalf("List = %v, %v", names, err)
	}
	if err := p.Remove(h, name); err != nil {
		t.Fatal(err)
	}
	if _, err := p.Get(h, name, 0, get); !errors.Is(err, unix.ENODATA) {
		t.Fatalf("removed attribute remains visible: %v", err)
	}
	id, err := h.ID()
	if err != nil {
		t.Fatal(err)
	}
	p.InodeUnlinked(id)
	if err := p.Set(h, name, "three", unix.XATTR_CREATE); err != nil {
		t.Fatal(err)
	}
}
