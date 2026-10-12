//go:build linux || android

package hostfs

import (
	"os"
	"path/filepath"
	"runtime"
	"sync/atomic"
	"testing"
	"time"

	"github.com/LukeXeon/rosetta/core/assets"
)

func BenchmarkHostFSInitialize(b *testing.B) {
	data := b.TempDir()
	for range b.N {
		fs, err := Open(data, assets.New())
		if err != nil {
			b.Fatal(err)
		}
		if err := fs.Close(); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkHostFSNames(b *testing.B) {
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

func BenchmarkHostFSBucketWait(b *testing.B) {
	data := b.TempDir()
	workers := runtime.GOMAXPROCS(0)
	filesystems := make([]*Filesystem, workers)
	for i := range filesystems {
		fs, err := Open(data, assets.New())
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
