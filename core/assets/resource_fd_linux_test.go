//go:build !rosetta_mobile_assets

package assets

import (
	"bytes"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

// A pipe transfers successfully but MAP_SHARED fails with ENODEV.
type unmappableProxy struct {
	proxy.AssetFiles
	opens int
}

func (p *unmappableProxy) OpenProxyFD(string) (int32, error) {
	var pipe [2]int
	if err := unix.Pipe2(pipe[:], unix.O_CLOEXEC); err != nil {
		return -1, err
	}
	_ = unix.Close(pipe[1])
	p.opens++
	return int32(pipe[0]), nil
}

func TestResourceFDMappingFallback(t *testing.T) {
	p := &unmappableProxy{}
	r := New(p)
	for _, name := range []string{"xta64/lib/box64rc", "xta64/licenses/box64"} {
		want, err := r.ReadFile(name)
		if err != nil {
			t.Fatal(err)
		}
		raw, err := r.OpenFD(name)
		if err != nil {
			t.Fatal(err)
		}
		var stat unix.Stat_t
		if err := unix.Fstat(raw, &stat); err != nil || stat.Size != int64(len(want)) {
			t.Fatalf("%s memfd size %d: %v", name, stat.Size, err)
		}
		mapping, err := unix.Mmap(raw, 0, len(want), unix.PROT_READ, unix.MAP_SHARED)
		_ = unix.Close(raw)
		if err != nil {
			t.Fatal(err)
		}
		equal := bytes.Equal(mapping, want)
		if err := unix.Munmap(mapping); err != nil || !equal {
			t.Fatalf("%s mapped contents equal=%t, munmap=%v", name, equal, err)
		}
	}
	if p.opens != 1 {
		t.Fatalf("proxy opens after unsupported mmap: %d", p.opens)
	}
}
