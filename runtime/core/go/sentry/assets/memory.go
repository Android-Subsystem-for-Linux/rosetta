//go:build linux || android

package assets

import (
	"bytes"
	"context"
	"io"
	"io/fs"
	"maps"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fd"
)

// MemoryResources serves named in-memory EROFS images over anonymous memfds,
// implementing both Resources and proxy.AssetFiles for standalone harnesses
// and tests.
type MemoryResources struct {
	images map[string][]byte
}

var (
	_ Resources        = (*MemoryResources)(nil)
	_ proxy.AssetFiles = (*MemoryResources)(nil)
)

// NewMemory copies images and serves each named EROFS payload from a fresh
// offset-zero memfd.
func NewMemory(images map[string][]byte) *MemoryResources {
	copied := make(map[string][]byte, len(images))
	maps.Copy(copied, images)
	return &MemoryResources{images: copied}
}

// OpenImageFD returns a mappable offset-zero memfd for the named image.
func (m *MemoryResources) OpenImageFD(name string) (int, error) {
	data, ok := m.images[name]
	if !ok {
		return -1, &fs.PathError{Op: "openimagefd", Path: name, Err: fs.ErrNotExist}
	}
	return memfdFromBytes(name, data)
}

// OpenAssetFD implements proxy.AssetFiles so MemoryResources can be passed
// directly into sentry.BootWithTransport.
func (m *MemoryResources) OpenAssetFD(ctx context.Context, name string) (int64, error) {
	if err := ctx.Err(); err != nil {
		return -1, err
	}
	raw, err := m.OpenImageFD(name)
	if err != nil {
		return -1, err
	}
	return int64(raw), nil
}

func memfdFromBytes(name string, data []byte) (int, error) {
	raw, err := unix.MemfdCreate("asl-resource-erofs", unix.MFD_CLOEXEC)
	if err != nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: name, Err: err}
	}
	// Keep the open description at offset zero. Android can allow a memfd
	// while denying a second open of it through /proc/self/fd.
	if _, err := io.Copy(io.NewOffsetWriter(fd.NewReadWriter(raw), 0), bytes.NewReader(data)); err != nil {
		_ = unix.Close(raw)
		return -1, &fs.PathError{Op: "openimagefd", Path: name, Err: err}
	}
	return raw, nil
}
