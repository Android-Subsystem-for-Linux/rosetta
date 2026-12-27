// Package proxy contains the process-local interfaces implemented by Android.
package proxy

import "context"

// AssetSlice describes a readable, mappable byte range inside an open host FD
// returned by AssetFiles.OpenAssetSlice.
//
//gobind:record
type AssetSlice struct {
	// FD is an owned FD_CLOEXEC host file descriptor on success, or -1 on error.
	FD int64
	// Offset is the page-aligned byte offset of the image payload inside FD.
	Offset int64
	// Length is the byte length of the image payload inside FD (0 means to EOF).
	Length int64
	// Errno is 0 on success, or a positive Linux errno when unavailable.
	Errno int64
}

// AssetFiles opens APK assets as mappable host FD slices.
//
//gobind:export
type AssetFiles interface {
	// OpenAssetSlice transfers an owned FD and byte range (Offset, Length) for
	// the named asset, or sets Errno > 0 (with FD == -1) on failure.
	OpenAssetSlice(ctx context.Context, name string) (AssetSlice, error)
}
