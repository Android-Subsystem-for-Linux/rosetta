//go:build android && asl_mobile_assets

package assets

import (
	"context"
	"io/fs"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/gobind/goasync"
	coreassets "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/assets"
	"golang.org/x/sys/unix"
)

// OpenImageFD requests the shared mappable FD for ImageName.
func (m *ResourceManager) OpenImageFD() (int, error) {
	if m.apk == nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: coreassets.ImageName, Err: unix.EINVAL}
	}
	raw, err := goasync.AwaitInt64(context.Background(), func(cb goasync.Int64Completion) goasync.CancelHandle {
		return m.apk.OpenAssetFDAsync(coreassets.ImageName, cb)
	})
	if err != nil {
		return -1, &fs.PathError{Op: "openimagefd", Path: coreassets.ImageName, Err: err}
	}
	if raw < 0 {
		return -1, &fs.PathError{Op: "openimagefd", Path: coreassets.ImageName, Err: unix.Errno(-raw)}
	}
	return int(raw), nil
}
