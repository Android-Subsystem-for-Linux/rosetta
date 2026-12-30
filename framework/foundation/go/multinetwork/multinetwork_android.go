//go:build android && cgo

// Package multinetwork wraps Android NDK <android/multinetwork.h> socket
// binding and async netd DNS resolver APIs (API 29+).
package multinetwork

/*
#cgo LDFLAGS: -landroid
#include <android/multinetwork.h>
#include <stdint.h>
*/
import "C"

import (
	"errors"
	"unsafe"

	"golang.org/x/sys/unix"
)

// SetSockNetwork binds socket fd to the Android network identified by handle
// (0 unbinds to the process default network). Invalid or disconnected handles
// normalize to ENETUNREACH so callers fail closed consistently.
func SetSockNetwork(handle uint64, fd int) error {
	rc, err := C.android_setsocknetwork(C.net_handle_t(handle), C.int(fd))
	if rc == 0 {
		return nil
	}
	if err == nil || errors.Is(err, unix.EINVAL) || errors.Is(err, unix.ENONET) {
		return unix.ENETUNREACH
	}
	return err
}

// ResNSend submits a raw DNS wire query to Android netd for the given network
// handle (0 uses the default network) and returns a pollable result FD.
func ResNSend(handle uint64, query []byte) (int, error) {
	if len(query) == 0 {
		return -1, unix.EINVAL
	}
	// SAFETY: len(query) > 0 guarantees &query[0] points to a live buffer for the call duration.
	fd := int(C.android_res_nsend(
		C.net_handle_t(handle),
		(*C.uint8_t)(unsafe.Pointer(&query[0])),
		C.size_t(len(query)),
		0,
	))
	if fd < 0 {
		return -1, unix.Errno(-fd)
	}
	return fd, nil
}

// ResNResult reads the DNS response from a ready FD returned by ResNSend and
// closes fd per NDK contract. If n > len(buf), the response was truncated.
func ResNResult(fd int, buf []byte) (n, rcode int, err error) {
	if len(buf) == 0 {
		return 0, 0, unix.EINVAL
	}
	var cRcode C.int
	// SAFETY: len(buf) > 0 guarantees &buf[0] points to writable memory of len(buf) bytes.
	rc := int(C.android_res_nresult(
		C.int(fd),
		&cRcode,
		(*C.uint8_t)(unsafe.Pointer(&buf[0])),
		C.size_t(len(buf)),
	))
	if rc < 0 {
		return 0, 0, unix.Errno(-rc)
	}
	return rc, int(cRcode), nil
}

// ResCancel cancels a pending ResNSend query and closes fd.
func ResCancel(fd int) {
	C.android_res_cancel(C.int(fd))
}
