//go:build linux || android

package decorfs

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sync/atomic"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func BenchmarkDecorFSInitialize(b *testing.B) {
	data := b.TempDir()
	for range b.N {
		fs, err := OpenHost(data)
		if err != nil {
			b.Fatal(err)
		}
		if err := fs.Close(); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkDecorFSNames(b *testing.B) {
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

func BenchmarkDecorFSBucketWait(b *testing.B) {
	data := b.TempDir()
	workers := runtime.GOMAXPROCS(0)
	filesystems := make([]*Host, workers)
	for i := range filesystems {
		fs, err := OpenHost(data)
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

// BenchmarkDecorFSCreateUnlink covers non-default owner creation and unlink.
func BenchmarkDecorFSCreateUnlink(b *testing.B) {
	var f fixture
	f.open(b, b.TempDir(), b.TempDir())
	b.ResetTimer()
	for range b.N {
		file, dataFD, err := f.root.Create("fresh", unix.O_RDWR, 0o600, 42, 43)
		if err != nil {
			b.Fatal(err)
		}
		if dataFD >= 0 {
			_ = unix.Close(dataFD)
		}
		file.Close()
		if err := f.root.Unlink("fresh", 0); err != nil {
			b.Fatal(err)
		}
	}
}

// BenchmarkDecorFSCreateUnlinkDefaultOwner covers the zero-lock 0:0 fast path.
func BenchmarkDecorFSCreateUnlinkDefaultOwner(b *testing.B) {
	var f fixture
	f.open(b, b.TempDir(), b.TempDir())
	b.ResetTimer()
	for range b.N {
		file, dataFD, err := f.root.Create("fresh", unix.O_RDWR, 0o600, 0, 0)
		if err != nil {
			b.Fatal(err)
		}
		if dataFD >= 0 {
			_ = unix.Close(dataFD)
		}
		file.Close()
		if err := f.root.Unlink("fresh", 0); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkDecorFSReadDir(b *testing.B) {
	var f fixture
	f.open(b, b.TempDir(), b.TempDir())
	for i := range 100 {
		if err := os.WriteFile(filepath.Join(f.path, fmt.Sprintf("entry-%03d", i)), nil, 0o600); err != nil {
			b.Fatal(err)
		}
	}
	fd, err := f.root.Open(unix.O_RDONLY | unix.O_DIRECTORY)
	if err != nil {
		b.Fatal(err)
	}
	defer func() { _ = unix.Close(fd) }()
	b.ResetTimer()
	for range b.N {
		entries, err := f.root.ReadDir(fd)
		if err != nil || len(entries) != 100 {
			b.Fatalf("readdir: len=%d err=%v", len(entries), err)
		}
	}
}

func BenchmarkDecorFSMetadata(b *testing.B) {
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

func BenchmarkDecorFSRevalidation(b *testing.B) {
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
					if err := f.root.RevalidateChild("source", cached, &stat); err != nil {
						b.Fatal(err)
					}
				}
			})
		})
	}
}

func BenchmarkDecorFSDataFD(b *testing.B) {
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
