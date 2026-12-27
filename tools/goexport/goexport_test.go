package goexport

import (
	"go/token"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

func TestStringListSetAndString(t *testing.T) {
	var list StringList
	if err := list.Set("alpha"); err != nil {
		t.Fatalf("Set(alpha) failed: %v", err)
	}
	if err := list.Set("beta"); err != nil {
		t.Fatalf("Set(beta) failed: %v", err)
	}
	if got := list.String(); got != "alpha,beta" {
		t.Fatalf("String() = %q, want %q", got, "alpha,beta")
	}
}

func TestParseExportsValidAndInvalid(t *testing.T) {
	got, err := ParseExports([]string{
		"example.com/a=/tmp/a.x",
		"example.com/b=/tmp/b.x",
	})
	if err != nil {
		t.Fatalf("ParseExports returned unexpected error: %v", err)
	}
	want := map[string]string{
		"example.com/a": "/tmp/a.x",
		"example.com/b": "/tmp/b.x",
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("ParseExports() = %v, want %v", got, want)
	}

	for _, bad := range []string{"noequals", "=onlyfile", "onlypkg="} {
		if _, err := ParseExports([]string{bad}); err == nil {
			t.Fatalf("ParseExports(%q) expected error, got nil", bad)
		}
	}
}

func TestIndexStdlibMapsArchivesAndSkipsIgnoredDirs(t *testing.T) {
	root := t.TempDir()
	for _, rel := range []string{
		"linux_arm64/fmt.a",
		"linux_arm64/net/http.a",
		"linux_arm64/README.txt",
		"include/runtime.h",
		"tool/compile.a",
	} {
		full := filepath.Join(root, filepath.FromSlash(rel))
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte("stub"), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	got, err := IndexStdlib(root)
	if err != nil {
		t.Fatalf("IndexStdlib failed: %v", err)
	}
	want := map[string]string{
		"fmt":      filepath.Join(root, "linux_arm64", "fmt.a"),
		"net/http": filepath.Join(root, "linux_arm64", "net", "http.a"),
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("IndexStdlib() = %v, want %v", got, want)
	}
}

func TestNewImporterRejectsInvalidInputs(t *testing.T) {
	root := t.TempDir()
	fset := token.NewFileSet()
	if _, err := NewImporter(fset, []string{"malformed"}, root); err == nil {
		t.Fatal("expected error for malformed -export entry")
	}
	if _, err := NewImporter(fset, nil, filepath.Join(root, "missing")); err == nil {
		t.Fatal("expected error for missing stdlib root")
	}
	imp, err := NewImporter(fset, nil, root)
	if err != nil {
		t.Fatalf("NewImporter failed on empty stdlib dir: %v", err)
	}
	if _, err := imp.Import("example.com/absent"); err == nil {
		t.Fatal("expected error importing absent package")
	}
}
