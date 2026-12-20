//go:build android && asl_mobile_assets

package assets

import (
	"context"
	"io/fs"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/mountspec"
	"golang.org/x/sys/unix"
)

// OpenImageFD requests the shared mappable FD for ImageName.
func (m *ResourceManager) OpenImageFD() (int, error) {
	if m.apk == nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: mountspec.ImageName, Err: unix.EINVAL}
	}
	raw, err := m.apk.OpenAssetFD(context.Background(), mountspec.ImageName)
	if err != nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: mountspec.ImageName, Err: err}
	}
	if raw < 0 {
		return -1, &fs.PathError{Op: "openimagefd", Path: mountspec.ImageName, Err: unix.Errno(-raw)}
	}
	return int(raw), nil
}
