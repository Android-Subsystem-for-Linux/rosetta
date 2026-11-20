//go:build linux || android

package decorfs

import (
	"errors"

	"golang.org/x/sys/unix"
)

// flush persists the tables this process wrote. Close holds the lifetime lock,
// which keeps this process's leases out; peers may hold the buckets meanwhile,
// so flush syncs the mappings without a lease and never waits for them.
func (fs *hostState) flush() error {
	var failure error
	for _, table := range fs.store.tables {
		if table.dirty.Load() {
			failure = errors.Join(failure, table.sync())
		}
	}
	return failure
}

func (f *hostFile) Sync(fd int, dataOnly bool) error {
	flags := uint32(unix.O_RDONLY)
	if f.fileType == unix.S_IFDIR {
		flags |= unix.O_DIRECTORY
	}
	actual := fd
	opened := -1
	defer func() {
		if opened >= 0 {
			_ = unix.Close(opened)
		}
	}()
	if err := f.access(unix.S_IRUSR, func() error {
		if actual < 0 || actual == f.FD() {
			var err error
			opened, err = f.openLocked(flags)
			if err != nil {
				return err
			}
			actual = opened
		}
		var stat unix.Statx_t
		return f.rawStat(actual, &stat)
	}); err != nil {
		return err
	}
	// Temporary access has been restored before persisting the real inode.
	if dataOnly {
		return unix.Fdatasync(actual)
	}
	if err := unix.Fsync(actual); err != nil {
		return err
	}
	// The table is mapped state, not a file descriptor: keep the write out of a
	// concurrent rewrite by holding the bucket lease across the sync.
	unlock, err := f.fs.lockFiles(false, f)
	if err != nil {
		return err
	}
	defer unlock()
	return f.fs.store.syncBucket(f.id.bucket())
}
