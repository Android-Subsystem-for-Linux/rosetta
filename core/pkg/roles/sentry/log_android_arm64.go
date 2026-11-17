//go:build android && arm64

package sentry

/*
#cgo LDFLAGS: -llog
#include <android/log.h>
#include <stdlib.h>

static inline void sentry_log_write(int priority, const char *message) {
    __android_log_write(priority, "Sentry", message);
}
*/
import "C"

import (
	"fmt"
	"time"
	"unsafe"

	"gvisor.dev/gvisor/pkg/log"
)

type androidLogEmitter struct{}

func (androidLogEmitter) Emit(_ int, level log.Level, _ time.Time, format string, values ...any) {
	priority := [...]C.int{C.ANDROID_LOG_WARN, C.ANDROID_LOG_INFO, C.ANDROID_LOG_DEBUG}[level]
	message := C.CString(fmt.Sprintf(format, values...))
	C.sentry_log_write(priority, message)
	// liblog copies the message synchronously; this function owns the C buffer.
	C.free(unsafe.Pointer(message))
}

func init() {
	log.SetTarget(androidLogEmitter{})
}
