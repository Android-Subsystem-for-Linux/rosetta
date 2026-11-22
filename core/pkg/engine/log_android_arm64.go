//go:build android && arm64

package engine

/*
#cgo LDFLAGS: -llog
#include <android/log.h>
#include <stdlib.h>

static inline void engine_log_write(int priority, const char *message) {
    __android_log_write(priority, "dockerd", message);
}
*/
import "C"

import "unsafe"

// logWrite appends one dockerd entry to logcat with an android.util.Log priority.
func logWrite(priority int32, entry string) {
	message := C.CString(entry)
	C.engine_log_write(C.int(priority), message)
	// liblog copies the message synchronously; this function owns the C buffer.
	C.free(unsafe.Pointer(message))
}
