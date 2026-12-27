//go:build linux || android

// Package assets provides one EROFS image resource abstraction for APK and standalone builds.
package assets

import (
	"context"
	"io/fs"
	"math"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

// ImageSlice describes a readable, mappable byte range inside an open host FD
// containing a packaged EROFS image.
type ImageSlice struct {
	FD     int
	Offset int64
	Length int64
}

// Resources opens packaged read-only EROFS images as mappable host FD slices.
type Resources interface {
	// OpenImage transfers a readable, mappable FD slice containing the named
	// EROFS image (e.g. mountspec.CoreImageName or
	// mountspec.FeatureImageName("graphics")). The caller owns FD.
	OpenImage(name string) (ImageSlice, error)
}

// ResourceManager delegates EROFS image opening to a process-local AssetFiles
// implementation (Android AssetSlices pool or MemoryResources).
type ResourceManager struct {
	apk proxy.AssetFiles
}

var _ Resources = (*ResourceManager)(nil)

// New wraps apk as a Resources provider; every slice apk returns must be
// page-aligned and support read-only shared mappings.
func New(apk proxy.AssetFiles) Resources {
	return &ResourceManager{apk: apk}
}

func closeSliceFD(fd int64) {
	if fd >= 0 && fd <= math.MaxInt32 {
		_ = unix.Close(int(fd))
	}
}

// OpenImage requests the shared mappable FD slice for the named EROFS asset.
func (m *ResourceManager) OpenImage(name string) (ImageSlice, error) {
	if m.apk == nil || name == "" {
		return ImageSlice{FD: -1}, &fs.PathError{Op: "openimage", Path: name, Err: unix.EINVAL}
	}
	slice, err := m.apk.OpenAssetSlice(context.Background(), name)
	if err != nil {
		closeSliceFD(slice.FD)
		return ImageSlice{FD: -1}, &fs.PathError{Op: "openimage", Path: name, Err: err}
	}
	if slice.Errno != 0 {
		closeSliceFD(slice.FD)
		errno := slice.Errno
		if errno < 0 {
			errno = -errno
		}
		return ImageSlice{FD: -1}, &fs.PathError{Op: "openimage", Path: name, Err: unix.Errno(errno)}
	}
	if slice.FD < 0 || slice.FD > math.MaxInt32 || slice.Offset < 0 || slice.Length < 0 {
		closeSliceFD(slice.FD)
		return ImageSlice{FD: -1}, &fs.PathError{Op: "openimage", Path: name, Err: unix.EINVAL}
	}
	return ImageSlice{
		FD:     int(slice.FD),
		Offset: slice.Offset,
		Length: slice.Length,
	}, nil
}
