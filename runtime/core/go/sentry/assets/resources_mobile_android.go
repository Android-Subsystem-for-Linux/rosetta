//go:build android && asl_mobile_assets

package assets

import (
	"context"
	"io/fs"

	"golang.org/x/sys/unix"
)

// OpenImageFD requests the shared mappable FD for the named EROFS asset.
func (m *ResourceManager) OpenImageFD(name string) (int, error) {
	if m.apk == nil || name == "" {
		return -1, &fs.PathError{Op: "openimagefd", Path: name, Err: unix.EINVAL}
	}
	raw, err := m.apk.OpenAssetFD(context.Background(), name)
	if err != nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: name, Err: err}
	}
	if raw < 0 {
		return -1, &fs.PathError{Op: "openimagefd", Path: name, Err: unix.Errno(-raw)}
	}
	return int(raw), nil
}
