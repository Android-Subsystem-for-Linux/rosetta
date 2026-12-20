//go:build android && arm64 && cgo

// Package stdioinit redirects stdout, stderr, and the standard log package to
// Android logcat during package initialization.
package stdioinit

import "github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/logcat"

func init() {
	logcat.RedirectStdio()
}
