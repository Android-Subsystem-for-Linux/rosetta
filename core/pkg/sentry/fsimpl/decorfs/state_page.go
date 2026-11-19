//go:build linux || android

package decorfs

import (
	"errors"
	"os"
	"sync/atomic"
	"unsafe"

	"golang.org/x/sys/unix"
)

// The state page is the only cross-process coordination file that is never
// replaced, so every mapping stays valid for the life of a process. It carries
// what a reader must answer before touching a bucket table: whether the table
// exists, how many decisions are pending in it, and whether it was rewritten
// since this process last mapped it.
const (
	statePageSize = 4096
	stateMagic    = 0x31534641 // "AFS1"
	stateVersion  = 1

	stateOffMagic      = 0
	stateOffVersion    = 4
	stateOffCreated    = 8   // [4]uint64, one bit per bucket
	stateOffPending    = 72  // [256]uint16
	stateOffGeneration = 584 // [256]uint32
	stateOffSeq        = 1608
	stateOffSynced     = 2632
)

type stateFile struct {
	path string
	file *os.File
	page []byte
}

func openStateFile(path string) (*stateFile, error) {
	file, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return nil, err
	}
	info, err := file.Stat()
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	if info.Size() < statePageSize {
		if err := file.Truncate(statePageSize); err != nil {
			_ = file.Close()
			return nil, err
		}
	}
	page, err := unix.Mmap(int(file.Fd()), 0, statePageSize, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	state := &stateFile{path: path, file: file, page: page}
	switch magic := state.load32(stateOffMagic); magic {
	case stateMagic:
		if version := state.load32(stateOffVersion); version != stateVersion {
			_ = state.close()
			return nil, unix.EIO
		}
	case 0:
		// A visible magic word commits the entire header to concurrent openers.
		state.store32(stateOffVersion, stateVersion)
		state.store32(stateOffMagic, stateMagic)
	default:
		// A foreign file in the private state path is not something to guess at.
		_ = state.close()
		return nil, unix.EIO
	}
	return state, nil
}

func (s *stateFile) close() error {
	var failure error
	if s.page != nil {
		failure = unix.Munmap(s.page)
		s.page = nil
	}
	if s.file != nil {
		failure = errors.Join(failure, s.file.Close())
		s.file = nil
	}
	return failure
}

func (s *stateFile) load32(offset int) uint32 {
	// SAFETY: page is a MAP_SHARED mapping of exactly statePageSize bytes and
	// every offset used here is four-byte aligned inside that mapping.
	return atomic.LoadUint32((*uint32)(unsafe.Pointer(&s.page[offset])))
}

func (s *stateFile) store32(offset int, value uint32) {
	// SAFETY: same mapping and alignment argument as load32.
	atomic.StoreUint32((*uint32)(unsafe.Pointer(&s.page[offset])), value)
}

func (s *stateFile) compare32(offset int, old, next uint32) bool {
	// SAFETY: same mapping and alignment argument as load32.
	return atomic.CompareAndSwapUint32((*uint32)(unsafe.Pointer(&s.page[offset])), old, next)
}

func (s *stateFile) load64(offset int) uint64 {
	// SAFETY: page is a MAP_SHARED mapping of statePageSize bytes; the created
	// bitmap starts at a multiple of eight and every word is eight-byte aligned.
	return atomic.LoadUint64((*uint64)(unsafe.Pointer(&s.page[offset])))
}

func (s *stateFile) compare64(offset int, old, next uint64) bool {
	// SAFETY: same mapping and alignment argument as load64.
	return atomic.CompareAndSwapUint64((*uint64)(unsafe.Pointer(&s.page[offset])), old, next)
}

func (s *stateFile) created(bucket uint8) bool {
	return s.load64(stateOffCreated+int(bucket)/64*8)&(uint64(1)<<(bucket%64)) != 0
}

func (s *stateFile) markCreated(bucket uint8) {
	offset := stateOffCreated + int(bucket)/64*8
	bit := uint64(1) << (bucket % 64)
	for {
		word := s.load64(offset)
		if word&bit != 0 || s.compare64(offset, word, word|bit) {
			return
		}
	}
}

// Pending counts are 16-bit fields packed two per 32-bit word. A pair is updated
// with a compare-and-swap so a writer of one bucket cannot tear its neighbour.
func (s *stateFile) pending(bucket uint8) uint16 {
	word := s.load32(stateOffPending + int(bucket)/2*4)
	if bucket%2 == 0 {
		return uint16(word)
	}
	return uint16(word >> 16)
}

func (s *stateFile) setPending(bucket uint8, value uint16) {
	offset := stateOffPending + int(bucket)/2*4
	shift := uint(0)
	if bucket%2 != 0 {
		shift = 16
	}
	updated := uint32(value) << shift
	for {
		word := s.load32(offset)
		if s.compare32(offset, word, word&^(uint32(0xffff)<<shift)|updated) {
			return
		}
	}
}

func (s *stateFile) generation(bucket uint8) uint32 {
	return s.load32(stateOffGeneration + int(bucket)*4)
}

func (s *stateFile) bumpGeneration(bucket uint8) {
	s.store32(stateOffGeneration+int(bucket)*4, s.generation(bucket)+1)
}

func (s *stateFile) seq(bucket uint8) uint32 {
	return s.load32(stateOffSeq + int(bucket)*4)
}

func (s *stateFile) bumpSeq(bucket uint8) {
	s.store32(stateOffSeq+int(bucket)*4, s.seq(bucket)+1)
}

func (s *stateFile) synced(bucket uint8) uint32 {
	return s.load32(stateOffSynced + int(bucket)*4)
}

func (s *stateFile) markSynced(bucket uint8, value uint32) {
	s.store32(stateOffSynced+int(bucket)*4, value)
}
