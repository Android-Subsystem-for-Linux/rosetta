//go:build linux && !rosetta_mobile_assets

package assets

import (
	"bytes"
	"io"
	"io/fs"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fd"
)

func (*ResourceManager) OpenImageFD() (int, error) {
	raw, err := unix.MemfdCreate("rosetta-resource-erofs", unix.MFD_CLOEXEC)
	if err != nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: ImageName, Err: err}
	}
	// Keep the open description at offset zero. Android can allow a memfd
	// while denying a second open of it through /proc/self/fd.
	if _, err := io.Copy(io.NewOffsetWriter(fd.NewReadWriter(raw), 0), bytes.NewReader(packagedImage)); err != nil {
		_ = unix.Close(raw)
		return -1, &fs.PathError{Op: "openimagefd", Path: ImageName, Err: err}
	}
	return raw, nil
}
