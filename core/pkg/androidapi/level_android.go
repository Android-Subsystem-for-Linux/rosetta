//go:build android && cgo

// Package androidapi reads the native device API level once per process.
package androidapi

/*
#include <android/api-level.h>
*/
import "C"

import "sync"

// Below API 29 the NDK header inlines __system_property_get. The product
// compiles for API 26, so this does not require a newer libc symbol.
var deviceLevel = sync.OnceValue(func() int { return int(C.android_get_device_api_level()) })

func Level() int { return deviceLevel() }

// Older Android app seccomp policies reject these calls instead of returning
// ENOSYS. Kernel capability checks remain necessary on permitted versions.
func StatxAllowed() bool      { return Level() >= 30 }
func MembarrierAllowed() bool { return Level() >= 29 }
