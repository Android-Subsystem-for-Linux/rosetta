//go:build android && arm64 && cgo

// Package logcat appends entries to Android's log buffer for Go code that has no
// android.util.Log: the Sentry's gVisor logger and the engine's logrus hook.
package logcat

/*
#cgo LDFLAGS: -llog
#include <android/log.h>
#include <stdlib.h>

static inline void logcat_write(int priority, const char *tag, const char *message) {
	__android_log_write(priority, tag, message);
}
*/
import "C"

import "unsafe"

// Priorities of __android_log_write, as android/log.h declares them.
const (
	Verbose int32 = 2
	Debug   int32 = 3
	Info    int32 = 4
	Warn    int32 = 5
	Error   int32 = 6
	Fatal   int32 = 7
)

// Logger writes to one tag. The tag is copied once and lives as long as the
// process, so callers keep one Logger per tag instead of creating it per entry.
type Logger struct {
	tag *C.char
}

// New returns a Logger for a logcat tag.
func New(tag string) *Logger {
	return &Logger{tag: C.CString(tag)}
}

// Write appends one entry with the given priority.
func (l *Logger) Write(priority int32, message string) {
	if l == nil || l.tag == nil {
		return
	}
	c := C.CString(message)
	C.logcat_write(C.int(priority), l.tag, c)
	// liblog copies the message synchronously; this call owns the C buffer.
	C.free(unsafe.Pointer(c))
}

// Close releases the native tag buffer held by l. Callers must not invoke Write
// concurrently with or after Close.
func (l *Logger) Close() {
	if l == nil || l.tag == nil {
		return
	}
	C.free(unsafe.Pointer(l.tag))
	l.tag = nil
}
