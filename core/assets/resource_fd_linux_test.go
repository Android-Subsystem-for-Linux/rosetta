//go:build !rosetta_mobile_assets

package assets

import (
	"bytes"
	"testing"

	"golang.org/x/sys/unix"
)

// Standalone builds read embed.FS and must hand out a mappable memfd.
func TestResourceFDMemfd(t *testing.T) {
	const name = "xta64/etc/box64rc"
	want, err := packagedResources.ReadFile("files/" + directory + "/" + name)
	if err != nil {
		t.Fatal(err)
	}
	raw, err := New(nil).OpenFD(name)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(raw) }()
	mapping, err := unix.Mmap(raw, 0, len(want), unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Munmap(mapping) }()
	if !bytes.Equal(mapping, want) {
		t.Fatalf("%s mapped contents differ", name)
	}
}
