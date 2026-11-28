//go:build !rosetta_mobile_assets

package assets

import (
	"bytes"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

// Standalone builds read embed.FS and must hand out a mappable memfd.
func TestResourceFDMemfd(t *testing.T) {
	r := New(nil)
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
}

// The provider picks the backend; a negative value is its errno, not a reason
// to build a second FD here.
type scriptedAssets struct {
	proxy.AssetFiles
	fd  int32
	err error
}

func (a *scriptedAssets) OpenAssetFD(string) (int32, error) { return a.fd, a.err }

func TestResourceFDBackendErrors(t *testing.T) {
	for _, errno := range []unix.Errno{unix.ENODEV, unix.EACCES} {
		_, err := New(&scriptedAssets{fd: -int32(errno)}).OpenFD("xta64/lib/box64rc")
		if !errors.Is(err, errno) {
			t.Fatalf("errno %d: %v", errno, err)
		}
		var pathError *fs.PathError
		if !errors.As(err, &pathError) || pathError.Op != "openfd" {
			t.Fatalf("errno %d outside a path error: %v", errno, err)
		}
	}
	transport := errors.New("binder died")
	if _, err := New(&scriptedAssets{fd: -1, err: transport}).OpenFD("xta64/lib/box64rc"); !errors.Is(err, transport) {
		t.Fatalf("transport error: %v", err)
	}
}

func TestResourceFDPassThrough(t *testing.T) {
	path := filepath.Join(t.TempDir(), "contents")
	if err := os.WriteFile(path, []byte("abc"), 0o600); err != nil {
		t.Fatal(err)
	}
	opened, err := unix.Open(path, unix.O_RDONLY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	fd, err := New(&scriptedAssets{fd: int32(opened)}).OpenFD("xta64/lib/box64rc")
	if err != nil {
		t.Fatal(err)
	}
	if fd != opened {
		_ = unix.Close(fd)
		t.Fatalf("provider FD replaced: %d, want %d", fd, opened)
	}
	_ = unix.Close(fd)
}
