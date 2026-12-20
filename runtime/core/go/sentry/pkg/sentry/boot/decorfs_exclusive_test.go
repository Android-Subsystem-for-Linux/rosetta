//go:build linux || android

package boot

import (
	"fmt"
	"os"
	"slices"
	"strings"
	"testing"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func TestDecorFSExclusiveCaching(t *testing.T) {
	hostRoot := t.TempDir()
	if err := os.Mkdir(hostRoot+"/dir", 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(hostRoot+"/dir/file", []byte("hello"), 0o644); err != nil {
		t.Fatal(err)
	}
	mountDecorFSProbeOptions(t, hostRoot, false, true, true, "all", "open", nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)

		// Positive lookup caches dentry, metadata, and empty-xattr state.
		stat, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir/file"), &vfs.StatOptions{})
		if err != nil || stat.Size != 5 {
			t.Fatalf("initial stat: %+v err=%v", stat, err)
		}
		// Negative lookup caches ENOENT and clears automatically on local Create.
		if _, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir/missing"), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
			t.Fatalf("missing stat: %v", err)
		}
		if err := os.WriteFile(hostRoot+"/dir/missing", []byte("ext"), 0o644); err != nil {
			t.Fatal(err)
		}
		if _, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir/missing"), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
			t.Fatalf("expected cached ENOENT in Exclusive mode, got %v", err)
		}
		if err := os.Remove(hostRoot + "/dir/missing"); err != nil {
			t.Fatal(err)
		}
		created, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir/missing"), &vfs.OpenOptions{
			Flags: linux.O_CREAT | linux.O_EXCL | linux.O_RDWR, Mode: 0o640,
		})
		if err != nil {
			t.Fatalf("create over negative dentry: %v", err)
		}
		if _, err := created.Write(ctx, usermem.BytesIOSequence([]byte("local")), vfs.WriteOptions{}); err != nil {
			created.DecRef(ctx)
			t.Fatal(err)
		}
		created.DecRef(ctx)
		if stat, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir/missing"), &vfs.StatOptions{}); err != nil || stat.Size != 5 {
			t.Fatalf("stat after create: %+v err=%v", stat, err)
		}
		// Cached xattrs serve overlay-style GetXattr queries and update on Set/Remove.
		if _, err := fs.GetXattrAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir"), &vfs.GetXattrOptions{Name: "trusted.overlay.opaque"}); !linuxerr.Equals(linuxerr.ENODATA, err) {
			t.Fatalf("empty xattr: %v", err)
		}
		if err := fs.SetXattrAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir"), &vfs.SetXattrOptions{Name: "trusted.overlay.opaque", Value: "y"}); err != nil {
			t.Fatal(err)
		}
		if val, err := fs.GetXattrAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir"), &vfs.GetXattrOptions{Name: "trusted.overlay.opaque", Size: 16}); err != nil || val != "y" {
			t.Fatalf("cached xattr get: %q err=%v", val, err)
		}
		if err := fs.RemoveXattrAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir"), "trusted.overlay.opaque"); err != nil {
			t.Fatal(err)
		}
		if _, err := fs.GetXattrAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir"), &vfs.GetXattrOptions{Name: "trusted.overlay.opaque"}); !linuxerr.Equals(linuxerr.ENODATA, err) {
			t.Fatalf("removed xattr still cached: %v", err)
		}
		// Cached dirents update on local Unlink.
		readNames := func() string {
			t.Helper()
			dirFD, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir"), &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
			if err != nil {
				t.Fatal(err)
			}
			defer dirFD.DecRef(ctx)
			var names []string
			if err := dirFD.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(e vfs.Dirent) error {
				if e.Name != "." && e.Name != ".." {
					names = append(names, e.Name)
				}
				return nil
			})); err != nil {
				t.Fatal(err)
			}
			slices.Sort(names)
			return strings.Join(names, ",")
		}
		if got := readNames(); got != "file,missing" {
			t.Fatalf("cached dirents before unlink: %q", got)
		}
		if err := fs.UnlinkAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/dir/missing")); err != nil {
			t.Fatal(err)
		}
		if got := readNames(); got != "file" {
			t.Fatalf("cached dirents after unlink: %q", got)
		}
	})
}

func BenchmarkDecorFSExclusiveVsShared(b *testing.B) {
	for _, mode := range []struct {
		name      string
		exclusive bool
	}{
		{name: "Shared", exclusive: false},
		{name: "Exclusive", exclusive: true},
	} {
		b.Run(mode.name, func(b *testing.B) {
			hostRoot := b.TempDir()
			if err := os.MkdirAll(hostRoot+"/a/b", 0o755); err != nil {
				b.Fatal(err)
			}
			for i := range 50 {
				if err := os.WriteFile(fmt.Sprintf("%s/a/b/file-%02d", hostRoot, i), []byte("payload"), 0o644); err != nil {
					b.Fatal(err)
				}
			}
			mountDecorFSProbeOptions(b, hostRoot, false, mode.exclusive, true, "all", "open", nil, func(runtime *Runtime) {
				ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
				fs := runtime.Kernel.VFS()
				root := decorFSProbeRoot(b, runtime)

				// Warm positive dentry and shared handle.
				if _, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/a/b/file-00"), &vfs.StatOptions{}); err != nil {
					b.Fatal(err)
				}
				b.Run("StatAt", func(b *testing.B) {
					for range b.N {
						if _, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/a/b/file-00"), &vfs.StatOptions{}); err != nil {
							b.Fatal(err)
						}
					}
				})
				b.Run("StatAtMissing", func(b *testing.B) {
					for range b.N {
						if _, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/a/b/does-not-exist"), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
							b.Fatalf("missing stat: %v", err)
						}
					}
				})
				b.Run("GetXattrOpaque", func(b *testing.B) {
					for range b.N {
						if _, err := fs.GetXattrAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/a/b"), &vfs.GetXattrOptions{Name: "trusted.overlay.opaque"}); !linuxerr.Equals(linuxerr.ENODATA, err) {
							b.Fatalf("getxattr: %v", err)
						}
					}
				})
				b.Run("OpenClose", func(b *testing.B) {
					for range b.N {
						fd, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/a/b/file-00"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
						if err != nil {
							b.Fatal(err)
						}
						fd.DecRef(ctx)
					}
				})
				b.Run("IterDirents50", func(b *testing.B) {
					for range b.N {
						dirFD, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/a/b"), &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
						if err != nil {
							b.Fatal(err)
						}
						count := 0
						if err := dirFD.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(vfs.Dirent) error {
							count++
							return nil
						})); err != nil {
							dirFD.DecRef(ctx)
							b.Fatal(err)
						}
						dirFD.DecRef(ctx)
						if count != 52 {
							b.Fatalf("dirents=%d, want 52", count)
						}
					}
				})
			})
		})
	}
}
