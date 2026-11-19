//go:build linux || android

package decorfs

import (
	"errors"

	"golang.org/x/sys/unix"
)

// Close holds the lifetime lock. Other Sentries can still write or replace
// tables, so each dirty bucket is flushed under its normal shared lease.
func (fs *hostState) flush() error {
	if err := fs.namespace.lock(false); err != nil {
		return err
	}
	defer fs.namespace.unlock(false)
	state := fs.store.state
	var failure error
	for i := range fs.buckets {
		index := uint8(i)
		if state.seq(index) == state.synced(index) {
			continue
		}
		b := &fs.buckets[i]
		if err := b.lock(false); err != nil {
			failure = errors.Join(failure, err)
			continue
		}
		failure = errors.Join(failure, fs.store.syncBucket(index))
		b.unlock(false)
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
	if err := f.access(false, unix.S_IRUSR, func() error {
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
	unlock, err := f.fs.lockBucket(false, f.id.bucket())
	if err != nil {
		return err
	}
	defer unlock()
	return f.fs.store.syncBucket(f.id.bucket())
}
