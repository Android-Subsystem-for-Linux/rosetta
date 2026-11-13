//go:build linux || android

package appfs

import (
	"os"
	"sync/atomic"
	"unsafe"

	"golang.org/x/sys/unix"
)

const (
	// revisionSlotSize spaces publication slots one cache line apart so that
	// writers to different buckets do not invalidate each other's cache line.
	revisionSlotSize = 64

	// operationsSlot publishes changes to file_operations. The remaining slots
	// publish metadata changes for the bucket at index slot-1.
	operationsSlot   = 0
	metadataSlotBase = 1

	// invalidEpoch never matches a mapped slot value. It forces the first
	// operations query after a store is opened, even though slot 0 may already
	// contain an even value left by another process.
	invalidEpoch int64 = -1

	revisionSlots = metadataSlotBase + bucketCount
	revisionSize  = revisionSlots * revisionSlotSize
)

// epochToken is one slot advanced to an odd epoch by beginEpoch.
type epochToken struct {
	slot   int
	serial int64
}

// openRevision maps the shared publication slots. Every Sentry process opening
// the same data directory shares the pages, so a commit anywhere invalidates
// the affected cache entries everywhere without a SQL round trip per lease.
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
	revision, err := unix.Mmap(int(file.Fd()), 0, revisionSize, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = file.Close()
		return err
	}
	s.revisionFile, s.revision = file, revision
	return nil
}

func (s *store) epochWord(slot int) *int64 {
	// SAFETY: revision is a page-aligned MAP_SHARED mapping of exactly
	// revisionSize bytes, and slot is within [0, revisionSlots). Every slot
	// starts on a 64-byte boundary, so the int64 is aligned and fully inside
	// the mapping.
	return (*int64)(unsafe.Pointer(&s.revision[slot*revisionSlotSize]))
}

func (s *store) revisionSerial(slot int) int64 {
	return atomic.LoadInt64(s.epochWord(slot))
}

func (s *store) opsEpoch() int64 {
	return s.revisionSerial(operationsSlot)
}

func (s *store) metadataSlot(bucket uint8) int {
	return metadataSlotBase + int(bucket)
}

func (s *store) bucketEpoch(bucket uint8) int64 {
	return s.revisionSerial(s.metadataSlot(bucket))
}

// beginEpoch runs before COMMIT while SQLite's writer lock is held. A previous
// writer may still be publishing completion after its COMMIT.
func (s *store) beginEpoch(slot int) epochToken {
	word := s.epochWord(slot)
	for {
		previous := atomic.LoadInt64(word)
		serial := previous + 1 + (previous & 1)
		if atomic.CompareAndSwapInt64(word, previous, serial) {
			return epochToken{slot: slot, serial: serial}
		}
	}
}

// beginEpochs advances every publication slot touched by one transaction.
// buckets must not contain duplicates.
func (s *store) beginEpochs(operations bool, buckets []uint8) []epochToken {
	tokens := make([]epochToken, 0, len(buckets)+1)
	if operations {
		tokens = append(tokens, s.beginEpoch(operationsSlot))
	}
	for _, bucket := range buckets {
		tokens = append(tokens, s.beginEpoch(s.metadataSlot(bucket)))
	}
	return tokens
}

// finishEpoch cannot publish a later writer's still-active transaction.
func (s *store) finishEpoch(token epochToken) {
	atomic.CompareAndSwapInt64(s.epochWord(token.slot), token.serial, token.serial+1)
}

func (s *store) finishEpochs(tokens []epochToken) {
	for _, token := range tokens {
		s.finishEpoch(token)
	}
}
