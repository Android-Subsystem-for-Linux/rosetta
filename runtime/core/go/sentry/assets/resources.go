// Package assets provides one EROFS image resource abstraction for APK and standalone builds.
package assets

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/hosted/proxy"

// Resources opens the packaged read-only EROFS image as a mappable host FD.
type Resources interface {
	// OpenImageFD transfers a readable, mappable FD starting at offset zero
	// containing the complete EROFS image. The caller owns it.
	OpenImageFD() (int, error)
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
