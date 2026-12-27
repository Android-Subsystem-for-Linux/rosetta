//go:build linux || android

package assets

import (
	"bytes"
	"context"
	"io"
	"io/fs"
	"maps"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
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

// OpenImage returns a mappable offset-zero memfd slice for the named image.
func (m *MemoryResources) OpenImage(name string) (ImageSlice, error) {
	data, ok := m.images[name]
	if !ok {
		return ImageSlice{FD: -1}, &fs.PathError{Op: "openimage", Path: name, Err: fs.ErrNotExist}
	}
	raw, err := memfdFromBytes(name, data)
	if err != nil {
		return ImageSlice{FD: -1}, err
	}
	return ImageSlice{FD: raw, Offset: 0, Length: int64(len(data))}, nil
}

// OpenAssetSlice implements proxy.AssetFiles so MemoryResources can be passed
// directly into sentry.BootWithTransport.
func (m *MemoryResources) OpenAssetSlice(ctx context.Context, name string) (proxy.AssetSlice, error) {
	if err := ctx.Err(); err != nil {
		return proxy.AssetSlice{FD: -1}, err
	}
	slice, err := m.OpenImage(name)
	if err != nil {
		return proxy.AssetSlice{FD: -1}, err
	}
	return proxy.AssetSlice{FD: int64(slice.FD), Offset: slice.Offset, Length: slice.Length}, nil
}

func memfdFromBytes(name string, data []byte) (int, error) {
	raw, err := unix.MemfdCreate("asl-resource-erofs", unix.MFD_CLOEXEC)
	if err != nil {
		return -1, &fs.PathError{Op: "openimage", Path: name, Err: err}
	}
	// Keep the open description at offset zero. Android can allow a memfd
	// while denying a second open of it through /proc/self/fd.
	if _, err := io.Copy(io.NewOffsetWriter(fd.NewReadWriter(raw), 0), bytes.NewReader(data)); err != nil {
		_ = unix.Close(raw)
		return -1, &fs.PathError{Op: "openimage", Path: name, Err: err}
	}
	return raw, nil
}
