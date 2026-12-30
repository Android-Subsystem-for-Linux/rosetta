//go:build (linux || android) && (!android || !cgo)

// Package sysfonts enumerates Android system font files via the NDK
// ASystemFontIterator API (API 29+).
package sysfonts

// SystemPaths returns nil outside Android cgo builds.
func SystemPaths() []string {
	return nil
}
