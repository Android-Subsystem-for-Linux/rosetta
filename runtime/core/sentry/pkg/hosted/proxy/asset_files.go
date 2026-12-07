// Package proxy contains the process-local interfaces implemented by Android.
package proxy

import "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"

type AssetFiles interface {
	// ReadDir returns an encoded AssetDirectory for an APK asset directory.
	ReadDir(name string) ([]byte, error)
	// OpenAssetFDAsync transfers a readable, mappable FD with offset zero, or a
	// negative errno when the asset cannot be served that way.
	OpenAssetFDAsync(name string, cb goasync.Int64Completion) goasync.CancelHandle
}
