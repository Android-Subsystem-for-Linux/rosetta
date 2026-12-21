//go:build linux || android

// Package assets provides one EROFS image resource abstraction for APK and standalone builds.
package assets

import (
	"context"
	"io/fs"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

// Resources opens packaged read-only EROFS images as mappable host FDs.
type Resources interface {
	// OpenImageFD transfers a readable, mappable FD starting at offset zero
	// containing the named EROFS image (e.g. mountspec.CoreImageName or
	// mountspec.FeatureImageName("display")). The caller owns it.
	OpenImageFD(name string) (int, error)
}

// ResourceManager delegates EROFS image opening to a process-local AssetFiles
// implementation (Android AssetFileProvider or MemoryResources).
type ResourceManager struct {
	apk proxy.AssetFiles
}

var _ Resources = (*ResourceManager)(nil)

// New wraps apk as a Resources provider; every FD apk returns must start at
// offset zero and support read-only shared mappings.
func New(apk proxy.AssetFiles) Resources {
	return &ResourceManager{apk: apk}
}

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
