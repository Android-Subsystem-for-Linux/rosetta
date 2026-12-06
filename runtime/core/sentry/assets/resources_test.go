//go:build !rosetta_mobile_assets

package assets

import (
	"encoding/json"
	"io/fs"
	"slices"
	"testing"
)

func TestResourceRawModesAndMetadata(t *testing.T) {
	resources := New(nil)
	for _, test := range []struct {
		directory string
		name      string
		mode      fs.FileMode
	}{
		{directory: ".", name: "init", mode: fs.ModeDir | 0o555},
		{directory: ".", name: "opt", mode: fs.ModeDir | 0o555},
		{directory: "init", name: "tini", mode: 0o444},
		{directory: "init", name: ".metadata", mode: 0o444},
		{directory: "opt", name: "glibc", mode: fs.ModeDir | 0o555},
		{directory: "opt/glibc", name: "SHA256SUMS", mode: 0o444},
		{directory: "opt/glibc/lib", name: "libc.so.6", mode: 0o444},
		{directory: "opt/glibc/lib", name: ".metadata", mode: 0o444},
		{directory: "opt/xta64", name: "boot", mode: 0o444},
		{directory: "opt/xta64", name: ".metadata", mode: 0o444},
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

	for _, test := range []struct {
		path string
		want string
	}{
		{path: "init/.metadata", want: "tini"},
		{path: "opt/xta64/.metadata", want: "boot"},
		{path: "opt/glibc/lib/.metadata", want: "libc.so.6"},
		{path: "opt/glibc/lib/.metadata", want: "ld-linux-aarch64.so.1"},
	} {
		raw, err := resources.ReadFile(test.path)
		if err != nil {
			t.Fatalf("ReadFile(%q): %v", test.path, err)
		}
		var meta struct {
			Executables []string `json:"executables"`
		}
		if err := json.Unmarshal(raw, &meta); err != nil {
			t.Fatalf("unmarshal %q: %v", test.path, err)
		}
		if !slices.Contains(meta.Executables, test.want) {
			t.Fatalf("%s executables=%v, want %q", test.path, meta.Executables, test.want)
		}
	}
}
