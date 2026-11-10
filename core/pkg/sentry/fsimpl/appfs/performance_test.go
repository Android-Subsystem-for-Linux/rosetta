//go:build linux || android

package appfs

import (
	"os"
	"path/filepath"
	"runtime"
	"sync/atomic"
	"testing"
	"time"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
)

func BenchmarkAppFSInitialize(b *testing.B) {
	data := b.TempDir()
	for range b.N {
		fs, err := openHostState(data, assets.New())
		if err != nil {
			b.Fatal(err)
		}
		if err := fs.Close(); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkAppFSNames(b *testing.B) {
	var f fixture
	f.open(b, b.TempDir(), b.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "source"), []byte("source"), 0o600); err != nil {
		b.Fatal(err)
	}
	original := f.lookup("source")
	alias, err := f.convert(original, "source", "warmup")
	if err != nil {
		b.Fatal(err)
	}
	alias.Close()
	if err := f.root.Unlink("warmup", 0); err != nil {
		b.Fatal(err)
	}
	b.ResetTimer()
	for range b.N {
		file, err := f.root.Link(original, "alias")
		if err != nil {
			b.Fatal(err)
		}
		file.Close()
		if err := f.root.Unlink("alias", 0); err != nil {
			b.Fatal(err)
		}
	}
	b.ReportMetric(float64(b.N)*2/b.Elapsed().Seconds(), "names/s")
}

func BenchmarkAppFSBucketWait(b *testing.B) {
	data := b.TempDir()
	workers := runtime.GOMAXPROCS(0)
	filesystems := make([]*hostState, workers)
	for i := range filesystems {
		fs, err := openHostState(data, assets.New())
		if err != nil {
			b.Fatal(err)
		}
		filesystems[i] = fs
		b.Cleanup(func() { _ = fs.Close() })
		unlock, err := fs.lockBuckets(true, 42)
		if err != nil {
			b.Fatal(err)
		}
		unlock()
	}
	var next atomic.Uint32
	var waiting atomic.Int64
	b.ResetTimer()
	b.RunParallel(func(pb *testing.PB) {
		fs := filesystems[int(next.Add(1))-1]
		for pb.Next() {
			start := time.Now()
			unlock, err := fs.lockBuckets(true, 42)
			if err != nil {
				b.Fatal(err)
			}
			waiting.Add(time.Since(start).Nanoseconds())
			unlock()
		}
	})
	b.ReportMetric(float64(waiting.Load())/float64(b.N), "acquire-ns/op")
}

func BenchmarkAppFSMetadata(b *testing.B) {
	var f fixture
	f.open(b, b.TempDir(), b.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "source"), make([]byte, 4096), 0o600); err != nil {
		b.Fatal(err)
	}
	original := f.lookup("source")
	b.Run("Stat", func(b *testing.B) {
		var stat unix.Statx_t
		for range b.N {
			if err := original.Stat(original.FD(), &stat); err != nil {
				b.Fatal(err)
			}
		}
	})
	b.Run("Lookup", func(b *testing.B) {
		for range b.N {
			file, err := f.root.Lookup("source")
			if err != nil {
				b.Fatal(err)
			}
			file.Close()
		}
	})
}

func BenchmarkAppFSRevalidation(b *testing.B) {
	for _, test := range []struct {
		name                 string
		convert              bool
		cacheAfterConversion bool
	}{
		{name: "Ordinary"},
		{name: "ConvertedCachedInode", convert: true},
		{name: "ManagedAlias", convert: true, cacheAfterConversion: true},
	} {
		b.Run(test.name, func(b *testing.B) {
			var f fixture
			f.open(b, b.TempDir(), b.TempDir())
			if err := os.WriteFile(filepath.Join(f.path, "source"), nil, 0o600); err != nil {
				b.Fatal(err)
			}
			cached := f.lookup("source")
			if test.convert {
				alias, err := f.convert(cached, "source", "alias")
				if err != nil {
					b.Fatal(err)
				}
				alias.Close()
				if test.cacheAfterConversion {
					cached = f.lookup("source")
				}
			}
			b.Run("LookupStat", func(b *testing.B) {
				b.ReportAllocs()
				for range b.N {
					file, err := f.root.Lookup("source")
					if err != nil {
						b.Fatal(err)
					}
					var stat unix.Statx_t
					err = file.Stat(file.FD(), &stat)
					file.Close()
					if err != nil {
						b.Fatal(err)
					}
				}
			})
			b.Run("Revalidate", func(b *testing.B) {
				b.ReportAllocs()
				for range b.N {
					var stat unix.Statx_t
					if err := f.root.revalidateChild("source", cached, &stat); err != nil {
						b.Fatal(err)
					}
				}
			})
		})
	}
}

func BenchmarkAppFSDataFD(b *testing.B) {
	var f fixture
	f.open(b, b.TempDir(), b.TempDir())
	if err := os.WriteFile(filepath.Join(f.path, "source"), make([]byte, 4096), 0o600); err != nil {
		b.Fatal(err)
	}
	original := f.lookup("source")
	fd, err := original.Open(unix.O_RDWR)
	if err != nil {
		b.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	buffer := make([]byte, 4096)
	b.Run("Read", func(b *testing.B) {
		b.SetBytes(int64(len(buffer)))
		for range b.N {
			if n, err := unix.Pread(fd, buffer, 0); err != nil || n != len(buffer) {
				b.Fatalf("read: %d %v", n, err)
			}
		}
	})
	b.Run("WriteWithKillPriv", func(b *testing.B) {
		b.SetBytes(int64(len(buffer)))
		for range b.N {
			if err := original.DropCapability(); err != nil {
				b.Fatal(err)
			}
			if n, err := unix.Pwrite(fd, buffer, 0); err != nil || n != len(buffer) {
				b.Fatalf("write: %d %v", n, err)
			}
		}
	})
}

// A second SQLite connection models the shared single-statement writer while
// appfs continuously changes names; it is not a Room/Worker latency
// measurement. Both variants use the same probe table, query and native UID.
func BenchmarkAppFSSharedWriter(b *testing.B) {
	for _, names := range []bool{false, true} {
		label := "Idle"
		if names {
			label = "WithNames"
		}
		b.Run(label, func(b *testing.B) {
			var f fixture
			data := b.TempDir()
			f.open(b, data, b.TempDir())
			if err := os.WriteFile(filepath.Join(f.path, "source"), []byte("source"), 0o600); err != nil {
				b.Fatal(err)
			}
			original := f.lookup("source")
			alias, err := f.convert(original, "source", "warmup")
			if err != nil {
				b.Fatal(err)
			}
			alias.Close()
			if err := f.root.Unlink("warmup", 0); err != nil {
				b.Fatal(err)
			}
			writer, err := openHostState(data, assets.New())
			if err != nil {
				b.Fatal(err)
			}
			defer func() { _ = writer.Close() }()
			if _, err := writer.store.db.Exec("CREATE TABLE appfs_writer_probe(value INTEGER NOT NULL)"); err != nil {
				b.Fatal(err)
			}
			if _, err := writer.store.db.Exec("INSERT INTO appfs_writer_probe VALUES(0)"); err != nil {
				b.Fatal(err)
			}
			statement, err := writer.store.db.Prepare("UPDATE appfs_writer_probe SET value=value+1")
			if err != nil {
				b.Fatal(err)
			}
			defer func() { _ = statement.Close() }()
			stop := make(chan struct{})
			done := make(chan error, 1)
			if names {
				go func() {
					for {
						select {
						case <-stop:
							done <- nil
							return
						default:
						}
						file, err := f.root.Link(original, "alias")
						if err != nil {
							done <- err
							return
						}
						file.Close()
						if err := f.root.Unlink("alias", 0); err != nil {
							done <- err
							return
						}
					}
				}()
			}
			defer func() {
				if names {
					close(stop)
					if err := <-done; err != nil {
						b.Error(err)
					}
				}
			}()
			b.ResetTimer()
			for range b.N {
				if _, err := statement.Exec(); err != nil {
					b.Fatal(err)
				}
			}
			b.StopTimer()
		})
	}
}
