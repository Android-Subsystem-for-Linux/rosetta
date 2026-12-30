//go:build (linux || android) && (!android || !cgo)

// Package multinetwork wraps Android NDK <android/multinetwork.h> socket
// binding and async netd DNS resolver APIs (API 29+).
package multinetwork

import "golang.org/x/sys/unix"

// SetSockNetwork is a no-op outside Android cgo builds.
func SetSockNetwork(_ uint64, _ int) error {
	return nil
}

// ResNSend reports ENOSYS outside Android cgo builds.
func ResNSend(_ uint64, _ []byte) (int, error) {
	return -1, unix.ENOSYS
}

// ResNResult reports ENOSYS outside Android cgo builds.
func ResNResult(_ int, _ []byte) (int, int, error) {
	return 0, 0, unix.ENOSYS
}

// ResCancel is a no-op outside Android cgo builds.
func ResCancel(_ int) {}
