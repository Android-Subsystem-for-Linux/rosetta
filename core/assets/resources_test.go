//go:build !rosetta_mobile_assets

package assets

import (
	"bytes"
	"encoding/xml"
	"errors"
	"io"
	"io/fs"
	"testing"
)

func TestResourceStreamsAndOwnership(t *testing.T) {
	resources := New()
	first, err := resources.Open("dbus/cache-introspection.xml")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = first.Close() }()
	second, err := resources.Open("dbus/cache-introspection.xml")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = second.Close() }()
	prefix := make([]byte, 8)
	if _, err := io.ReadFull(first, prefix); err != nil {
		t.Fatal(err)
	}
	if n, err := first.Read(nil); n != 0 || err != nil {
		t.Fatalf("empty read: %d %v", n, err)
	}
	all, err := resources.ReadFile("dbus/cache-introspection.xml")
	if err != nil {
		t.Fatal(err)
	}
	var node struct{ XMLName xml.Name }
	if err := xml.Unmarshal(all, &node); err != nil || node.XMLName.Local != "node" {
		t.Fatalf("XML resource: %v", err)
	}
	if _, err := second.Seek(0, io.SeekCurrent); err != nil {
		t.Fatal(err)
	}
	content, err := io.ReadAll(second)
	if err != nil || !bytes.Equal(content, all) {
		t.Fatal("Open handles share a read position")
	}
	all[0] = 0
	again, err := resources.ReadFile("dbus/cache-introspection.xml")
	if err != nil || again[0] != '<' {
		t.Fatal("ReadFile mutated the stored resource")
	}
	if err := first.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := first.Read(prefix); !errors.Is(err, fs.ErrClosed) {
		t.Fatalf("closed read: %v", err)
	}
	if _, err := first.Seek(0, io.SeekStart); !errors.Is(err, fs.ErrClosed) {
		t.Fatalf("closed seek: %v", err)
	}
	if err := first.Close(); err != nil {
		t.Fatal(err)
	}
}

func TestResourceNamesAndExistingLoader(t *testing.T) {
	resources := New()
	for _, name := range []string{".", "../x64loader/box64", "/x64loader/box64", "x64loader/../box64"} {
		if _, err := resources.Open(name); !errors.Is(err, fs.ErrInvalid) {
			t.Fatalf("name %q: %v", name, err)
		}
	}
	if _, err := resources.Open("missing/resource"); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("missing: %v", err)
	}
	loader, err := resources.Open("x64loader/box64")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = loader.Close() }()
	magic := make([]byte, 4)
	if _, err := io.ReadFull(loader, magic); err != nil || !bytes.Equal(magic, []byte{0x7f, 'E', 'L', 'F'}) {
		t.Fatalf("existing loader bytes: %x %v", magic, err)
	}
}
