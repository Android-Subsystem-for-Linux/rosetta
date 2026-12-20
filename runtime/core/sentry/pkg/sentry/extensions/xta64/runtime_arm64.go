//go:build (linux || android) && arm64

// Package xta64 defines the guest paths used by the runtime and its binfmt rule.
package xta64

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/assets"

const (
	ResourceDir    = "xta64"
	BasePath       = assets.OptMountPath + "/" + ResourceDir
	LoaderPath     = BasePath + "/boot"
	ConfigPath     = BasePath + "/etc/box64rc"
	Box64CachePath = "/var/cache/x64loader"
)
