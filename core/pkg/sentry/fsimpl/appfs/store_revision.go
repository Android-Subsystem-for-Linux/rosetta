//go:build linux || android

package appfs

import (
	"os"
	"sync/atomic"
	"unsafe"

	"golang.org/x/sys/unix"
)

const revisionSize = 8

// openRevision maps the shared commit counter. Every Sentry process opening the
// same data directory shares the page, so a commit anywhere invalidates the
// metadata cache everywhere without a SQL round trip per lease.
func (s *store) openRevision(path string) error {
	file, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return err
	}
	info, err := file.Stat()
	if err != nil {
		_ = file.Close()
		return err
	}
	if info.Size() < revisionSize {
		if err := file.Truncate(revisionSize); err != nil {
			_ = file.Close()
			return err
		}
	}
	// The mapping starts at a page boundary, so the first word is aligned.
	revision, err := unix.Mmap(int(file.Fd()), 0, revisionSize, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = file.Close()
		return err
	}
	s.revisionFile, s.revision = file, revision
	return nil
}

func (s *store) revisionSerial() int64 {
	return atomic.LoadInt64((*int64)(unsafe.Pointer(unsafe.SliceData(s.revision))))
}

// beginRevision runs before COMMIT while SQLite's writer lock is held.
// A previous writer may still be publishing completion after its COMMIT.
func (s *store) beginRevision() int64 {
	word := (*int64)(unsafe.Pointer(unsafe.SliceData(s.revision)))
	for {
		previous := atomic.LoadInt64(word)
		serial := previous + 1 + (previous & 1)
		if atomic.CompareAndSwapInt64(word, previous, serial) {
			return serial
		}
	}
}

// finishRevision cannot publish a later writer's still-active transaction.
func (s *store) finishRevision(serial int64) {
	atomic.CompareAndSwapInt64((*int64)(unsafe.Pointer(unsafe.SliceData(s.revision))), serial, serial+1)
}
