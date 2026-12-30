//go:build (linux || android) && !cgo

package ifaddrs

import "golang.org/x/sys/unix"

// List reports ENOSYS when cgo is disabled.
func List() ([]Interface, error) {
	return nil, unix.ENOSYS
}
