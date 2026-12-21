// Package assets provides one EROFS image resource abstraction for APK and standalone builds.
package assets

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/hosted/proxy"

// Resources opens packaged read-only EROFS images as mappable host FDs.
type Resources interface {
	// OpenImageFD transfers a readable, mappable FD starting at offset zero
	// containing the named EROFS image (e.g. mountspec.CoreImageName or
	// mountspec.FeatureImageName("display")). The caller owns it.
	OpenImageFD(name string) (int, error)
}

// ResourceManager owns backend selection; callers never inspect that backend.
type ResourceManager struct {
	apk proxy.AssetFiles
}

var _ Resources = (*ResourceManager)(nil)

// New takes the process-local asset opener on mobile; every FD it returns must
// support read-only shared mappings. Standalone callers pass nil.
func New(apk proxy.AssetFiles) Resources {
	return &ResourceManager{apk: apk}
}
