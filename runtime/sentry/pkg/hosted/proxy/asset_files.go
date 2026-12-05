// Package proxy contains the process-local interfaces implemented by Android.
package proxy

type AssetFiles interface {
	// ReadDir returns an encoded AssetDirectory for an APK asset directory.
	ReadDir(name string) ([]byte, error)
	// ReadFile returns the bytes of a small APK asset (e.g. .metadata) in-process.
	ReadFile(name string) ([]byte, error)
	// OpenAssetFD transfers a readable, mappable FD with offset zero, or a
	// negative errno when the asset cannot be served that way.
	OpenAssetFD(name string) (int32, error)
}
