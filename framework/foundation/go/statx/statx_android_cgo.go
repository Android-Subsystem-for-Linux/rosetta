//go:build android && cgo

package statx

/*
#include <android/api-level.h>
*/
import "C"

// Android API 29 seccomp kills processes calling statx(2) with SIGSYS; probe
// the device API level once at startup and enable statx only on API 30+.
var statxAllowed = int(C.android_get_device_api_level()) >= 30
