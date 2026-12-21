//go:build linux && !asl_mobile_assets

package assets

import (
	"bytes"
	"io"
	"io/fs"
	"maps"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/mountspec"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fd"
)

type embedResources struct {
	images map[string][]byte
}

// NewEmbed returns a standalone Resources serving the embedded core.erofs plus
// any extra named EROFS images supplied by the caller.
func NewEmbed(extra map[string][]byte) Resources {
	images := make(map[string][]byte, len(extra)+1)
	images[mountspec.CoreImageName] = packagedImage
	maps.Copy(images, extra)
	return &embedResources{images: images}
}

func (*ResourceManager) OpenImageFD(name string) (int, error) {
	if name != mountspec.CoreImageName {
		return -1, &fs.PathError{Op: "openimagefd", Path: name, Err: fs.ErrNotExist}
	}
	return memfdFromBytes(name, packagedImage)
}

func (e *embedResources) OpenImageFD(name string) (int, error) {
	data, ok := e.images[name]
	if !ok {
		return -1, &fs.PathError{Op: "openimagefd", Path: name, Err: fs.ErrNotExist}
	}
	return memfdFromBytes(name, data)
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
