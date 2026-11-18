// Package proxy contains the process-local interfaces implemented by Android.
package proxy

type AssetFiles interface {
	// ReadDir returns an encoded AssetDirectory for an APK asset directory.
	ReadDir(name string) ([]byte, error)
	// OpenProxyFD transfers a readable FD, or returns a negative AppFuse errno.
	OpenProxyFD(name string) (int32, error)
}
