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
// exists, how many decisions are pending in it, whether it was rewritten since
// this process last mapped it, and whether a writer holds the bucket.
const (
	statePageSize = 4096
	stateMagic    = 0x31534641 // "AFS1"
	stateVersion  = 1

	stateOffMagic      = 0
	stateOffVersion    = 4
	stateOffCreated    = 8    // [4]uint64, one bit per bucket
	stateOffPending    = 72   // [256]uint16
	stateOffGeneration = 584  // [256]uint32
	stateOffLease      = 1608 // [256]uint32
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

func (s *stateFile) add32(offset int, delta uint32) uint32 {
	// SAFETY: same mapping and alignment argument as load32.
	return atomic.AddUint32((*uint32)(unsafe.Pointer(&s.page[offset])), delta)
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

// The lease sequence works like gVisor's sync.SeqCount across processes: it is
// odd while a writer holds the bucket exclusively, so an observation that sees
// the same even value before and after read a state no writer touched. The
// writer side uses atomic read-modify-writes, which order its protected
// accesses inside the odd interval; the reader fences its loads before the
// final comparison. A writer that dies leaves the value odd until the next
// lease holder settles it.
func (s *stateFile) lease(bucket uint8) uint32 {
	return s.load32(stateOffLease + int(bucket)*4)
}

// enterWrite runs under the bucket's exclusive lease.
func (s *stateFile) enterWrite(bucket uint8) {
	offset := stateOffLease + int(bucket)*4
	if s.add32(offset, 1)&1 == 0 {
		s.add32(offset, 1) // The previous writer died inside: stay odd, but change the value.
	}
}

// leaveWrite runs under the bucket's exclusive lease.
func (s *stateFile) leaveWrite(bucket uint8) {
	s.add32(stateOffLease+int(bucket)*4, 1)
}

// settle completes the sequence of a writer that died. The caller holds a
// shared lease on the bucket, or the exclusive name barrier that drains every
// writer: an odd value then cannot belong to a live writer.
func (s *stateFile) settle(bucket uint8) {
	offset := stateOffLease + int(bucket)*4
	if value := s.load32(offset); value&1 != 0 {
		s.compare32(offset, value, value+1)
	}
}
