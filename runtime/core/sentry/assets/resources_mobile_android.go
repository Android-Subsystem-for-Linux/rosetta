//go:build android && rosetta_mobile_assets

package assets

import (
	"context"
	"io/fs"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	"golang.org/x/sys/unix"
)

// OpenImageFD requests the Supervisor-managed mappable FD for ImageName.
func (m *ResourceManager) OpenImageFD() (int, error) {
	if m.apk == nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: ImageName, Err: unix.EINVAL}
	}
	raw, err := goasync.AwaitInt64(context.Background(), func(cb goasync.Int64Completion) goasync.CancelHandle {
		return m.apk.OpenAssetFDAsync(ImageName, cb)
	})
	if err != nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: ImageName, Err: err}
	}
	if raw < 0 {
		return -1, &fs.PathError{Op: "openimagefd", Path: ImageName, Err: unix.Errno(-raw)}
	}
	return int(raw), nil
}
