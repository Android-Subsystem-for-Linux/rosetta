//go:build (linux || android) && arm64

// Package xta64 defines the guest paths used by the runtime and its binfmt rule.
package xta64

const (
	ResourceDir    = "xta64"
	BasePath       = "/sys/kernel/xta64"
	LoaderPath     = BasePath + "/loader"
	LibrariesPath  = BasePath + "/lib"
	Box64CachePath = "/var/cache/x64loader"
	LicensesPath   = BasePath + "/licenses"
)
