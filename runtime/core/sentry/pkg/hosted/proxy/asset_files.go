// Package proxy contains the process-local interfaces implemented by Android.
package proxy

import "context"

// AssetFiles opens APK assets as mappable host FDs.
//
//gobind:export
type AssetFiles interface {
	// OpenAssetFD transfers a readable, mappable FD with offset zero, or a
	// negative errno when the asset cannot be served that way.
	OpenAssetFD(ctx context.Context, name string) (int64, error)
}
