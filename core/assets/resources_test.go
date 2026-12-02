//go:build !rosetta_mobile_assets

package assets

import (
	"io/fs"
	"testing"
)

func TestResourceExecuteModes(t *testing.T) {
	resources := New(nil)
	for _, test := range []struct {
		directory string
		name      string
		mode      fs.FileMode
	}{
		{directory: ".", name: "sysroot", mode: fs.ModeDir | 0o555},
		{directory: "sysroot", name: "SHA256SUMS", mode: 0o444},
		{directory: "sysroot/lib", name: "libc.so.6", mode: 0o555},
		{directory: "docker", name: "docker-init", mode: 0o555},
	} {
		entries, err := resources.ReadDir(test.directory)
		if err != nil {
			t.Fatal(err)
		}
		found := false
		for _, entry := range entries {
			if entry.Name != test.name {
				continue
			}
			found = true
			if entry.Mode != test.mode {
				t.Fatalf("%s/%s mode=%#o, want %#o", test.directory, test.name, entry.Mode, test.mode)
			}
		}
		if !found {
			t.Fatalf("missing resource %s/%s", test.directory, test.name)
		}
	}
}
