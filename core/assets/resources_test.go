//go:build !rosetta_mobile_assets

package assets

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"io/fs"
	"strings"
	"testing"
)

func TestResourceStreamsAndOwnership(t *testing.T) {
	resources := New(nil)
	first, err := resources.Open("sysroot/SHA256SUMS")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = first.Close() }()
	second, err := resources.Open("sysroot/SHA256SUMS")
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
	all, err := resources.ReadFile("sysroot/SHA256SUMS")
	if err != nil {
		t.Fatal(err)
	}
	if len(all) == 0 || !bytes.Contains(all, []byte("lib/libc.so.6")) {
		t.Fatal("runtime manifest resource missing")
	}
	original := all[0]
	if _, err := second.Seek(0, io.SeekCurrent); err != nil {
		t.Fatal(err)
	}
	content, err := io.ReadAll(second)
	if err != nil || !bytes.Equal(content, all) {
		t.Fatal("Open handles share a read position")
	}
	all[0] = 0
	again, err := resources.ReadFile("sysroot/SHA256SUMS")
	if err != nil || again[0] != original {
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
	resources := New(nil)
	for _, name := range []string{".", "../xta64/boot", "/xta64/boot", "xta64/../boot"} {
		if _, err := resources.Open(name); !errors.Is(err, fs.ErrInvalid) {
			t.Fatalf("name %q: %v", name, err)
		}
	}
	if _, err := resources.Open("missing/resource"); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("missing: %v", err)
	}
	loader, err := resources.Open("xta64/boot")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = loader.Close() }()
	magic := make([]byte, 4)
	if _, err := io.ReadFull(loader, magic); err != nil || !bytes.Equal(magic, []byte{0x7f, 'E', 'L', 'F'}) {
		t.Fatalf("existing loader bytes: %x %v", magic, err)
	}
}

// Each component publishes the manifest of its own files: a shared library left in
// xta64 or a digest that does not match the payload makes the shipped list wrong.
func TestComponentManifests(t *testing.T) {
	resources := New(nil)
	required := map[string][]string{
		"sysroot": {
			"lib/ld-linux-aarch64.so.1", "lib/libc.so.6", "lib/libgcc_s.so.1",
			"licenses/libc6", "licenses/libgcc",
		},
		"xta64": {"boot", "etc/box64rc", "licenses/box64"},
	}
	for component, names := range required {
		raw, err := resources.ReadFile(component + "/SHA256SUMS")
		if err != nil {
			t.Fatal(err)
		}
		listed := make(map[string]bool)
		for _, line := range strings.Split(strings.TrimSuffix(string(raw), "\n"), "\n") {
			fields := strings.Fields(line)
			if len(fields) != 2 {
				t.Fatalf("%s manifest line %q", component, line)
			}
			content, err := resources.ReadFile(component + "/" + fields[1])
			if err != nil {
				t.Fatalf("%s manifest names %q: %v", component, fields[1], err)
			}
			if sum := sha256.Sum256(content); hex.EncodeToString(sum[:]) != fields[0] {
				t.Fatalf("%s manifest digest for %s", component, fields[1])
			}
			listed[fields[1]] = true
		}
		for _, name := range names {
			if !listed[name] {
				t.Fatalf("%s manifest omits %s", component, name)
			}
		}
		if component != "xta64" {
			continue
		}
		for name := range listed {
			if strings.HasPrefix(name, "lib/") {
				t.Fatalf("xta64 still carries shared runtime library %s", name)
			}
		}
	}
}
