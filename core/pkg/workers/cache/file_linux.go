//go:build linux

package cache

import "golang.org/x/sys/unix"

// publishFile atomically names a completed file without replacing an existing
// object. renameat2 avoids Android filesystem policies that reject hard links.
func publishFile(source, destination string) error {
	return unix.Renameat2(unix.AT_FDCWD, source, unix.AT_FDCWD, destination, unix.RENAME_NOREPLACE)
}
