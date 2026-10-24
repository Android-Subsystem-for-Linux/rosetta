//go:build linux || android

package appfs

import (
	"fmt"
	"os"
	"path/filepath"
	"testing"

	"golang.org/x/sys/unix"
)

func TestBirthRecoveryAtEveryPublicationBoundary(t *testing.T) {
	for _, action := range []string{"create", "directory", "symlink"} {
		for _, point := range []string{"prepared", "staged", "committed", "published", "finished"} {
			t.Run(action+"/"+point, func(t *testing.T) {
				c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
				c.kill(action, operationCreate, point)
				var f fixture
				f.open(t, c.data, c.path)
				file, err := f.root.Lookup("new")
				committed := point == "committed" || point == "published" || point == "finished"
				if !committed {
					if err != unix.ENOENT {
						if file != nil {
							file.Close()
						}
						t.Fatalf("uncommitted inode published: %v", err)
					}
				} else {
					if err != nil {
						t.Fatal(err)
					}
					defer file.Close()
					stat := f.stat(file.(*File))
					if stat.Uid != 42 || stat.Gid != 43 {
						t.Fatalf("incomplete ownership: %+v", stat)
					}
					if action == "symlink" {
						value, err := file.Readlink()
						if err != nil || value != "original-target" {
							t.Fatalf("symlink target: %q %v", value, err)
						}
					} else if stat.Mode&0o7777 != 0o400 {
						t.Fatalf("incomplete mode: %#o", stat.Mode)
					}
				}
				c.clean(&f)
			})
		}
	}
}

func TestConversionRecoveryAndRepeatedRecovery(t *testing.T) {
	for _, point := range []string{"prepared", "body-moved", "source-alias-created", "target-alias-created", "committed"} {
		for _, again := range []string{"", "recovering", "recovered"} {
			if point == "committed" && again != "" {
				continue
			}
			t.Run(point+"/"+again, func(t *testing.T) {
				c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
				if err := os.WriteFile(filepath.Join(c.path, "a"), []byte("original"), 0o600); err != nil {
					t.Fatal(err)
				}
				var owner fixture
				owner.open(t, c.data, c.path)
				original := owner.lookup("a")
				if err := original.SetXattr("user.kept", "value", 0); err != nil {
					t.Fatal(err)
				}
				c.kill("convert", operationConvert, point)
				if again != "" {
					c.kill("recover", operationConvert, again)
				}
				var f fixture
				f.open(t, c.data, c.path)
				a := f.lookup("a")
				if a.id != original.id {
					t.Fatal("original inode replaced")
				}
				b, err := f.root.Lookup("b")
				if point == "committed" {
					if err != nil {
						t.Fatal(err)
					}
					defer b.Close()
					if b.(*File).id != a.id || f.stat(a).Nlink != 2 {
						t.Fatal("committed aliases disagree")
					}
				} else if err != unix.ENOENT {
					if b != nil {
						b.Close()
					}
					t.Fatalf("uncommitted alias retained: %v", err)
				}
				if value, err := a.GetXattr("user.kept", 0); err != nil || value != "value" {
					t.Fatalf("attributes lost: %q %v", value, err)
				}
				c.clean(&f)
			})
		}
	}
}

func TestCountedNameRecovery(t *testing.T) {
	cases := []struct {
		action string
		kind   int
		point  string
		last   bool
	}{
		{"add", operationAdd, "alias-created", false}, {"add", operationAdd, "committed", false},
		{"unlink", operationRemove, "name-removed", false}, {"unlink", operationRemove, "committed", false},
		{"unlink", operationRemove, "name-removed", true}, {"unlink", operationRemove, "committed", true}, {"unlink", operationRemove, "body-removed", true},
		{"rename", operationRename, "name-replaced", false}, {"rename", operationRename, "committed", false},
		{"rename", operationRename, "name-replaced", true}, {"rename", operationRename, "committed", true}, {"rename", operationRename, "body-removed", true},
	}
	for _, item := range cases {
		t.Run(fmt.Sprintf("%s/%s/last=%t", item.action, item.point, item.last), func(t *testing.T) {
			c := crashCase{t: t, data: t.TempDir(), path: t.TempDir()}
			if err := os.WriteFile(filepath.Join(c.path, "a"), []byte("original"), 0o600); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(filepath.Join(c.path, "replacement"), []byte("replacement"), 0o600); err != nil {
				t.Fatal(err)
			}
			var owner fixture
			owner.open(t, c.data, c.path)
			original := owner.lookup("a")
			replacement := owner.lookup("replacement")
			if err := original.SetXattr("user.kept", "value", 0); err != nil {
				t.Fatal(err)
			}
			alias, err := owner.convert(original, "a", "b")
			if err != nil {
				t.Fatal(err)
			}
			alias.Close()
			if item.last {
				if err := owner.root.Unlink("a", 0); err != nil {
					t.Fatal(err)
				}
			}
			c.kill(item.action, item.kind, item.point)
			var f fixture
			f.open(t, c.data, c.path)
			committed := item.point == "committed" || item.point == "body-removed"
			count := uint32(2)
			if item.last {
				count = 1
			}
			switch item.action {
			case "add":
				extra, err := f.root.Lookup("c")
				if committed {
					if err != nil {
						t.Fatal(err)
					}
					extra.Close()
					count++
				} else if err != unix.ENOENT {
					t.Fatalf("failed add retained: %v", err)
				}
			case "unlink":
				b, err := f.root.Lookup("b")
				if committed {
					if err != unix.ENOENT {
						if b != nil {
							b.Close()
						}
						t.Fatalf("committed deletion restored: %v", err)
					}
					count--
				} else {
					if err != nil {
						t.Fatal(err)
					}
					b.Close()
				}
			case "rename":
				b := f.lookup("b")
				if committed {
					if b.id != replacement.id {
						t.Fatal("replacement identity lost")
					}
					if _, err := f.root.Lookup("replacement"); err != unix.ENOENT {
						t.Fatalf("source retained after rename: %v", err)
					}
					count--
				} else if b.id != original.id || f.lookup("replacement").id != replacement.id {
					t.Fatal("rollback did not restore both names")
				}

			}
			if stat := owner.stat(original); stat.Nlink != count {
				t.Fatalf("open inode count: got %d want %d", stat.Nlink, count)
			}
			if value, err := original.GetXattr("user.kept", 0); err != nil || value != "value" {
				t.Fatalf("open inode attributes lost: %q %v", value, err)
			}
			c.clean(&f)
		})
	}
}
