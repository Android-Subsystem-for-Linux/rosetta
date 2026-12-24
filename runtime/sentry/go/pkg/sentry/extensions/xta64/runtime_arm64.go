//go:build (linux || android) && arm64

// Package xta64 defines the guest paths used by the xta64 (X86/X64 to A64)
// runtime and its binfmt rules (xta64-x64 and xta64-x86).
package xta64

import "github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"

const (
	ResourceDir    = "xta64"
	BasePath       = mountspec.OptMountPath + "/" + ResourceDir
	LoaderPath     = BasePath + "/boot"
	ConfigPath     = BasePath + "/etc/box64rc"
	Box64CachePath = "/var/cache/x64loader"
)
