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
// per-bucket table existence/generation/lease/attribute epochs, capability
// counters for O(1) write-path privilege checks, and crash-recovery hints for
// Scrub.
const (
	statePageSize = 4096
	stateMagic    = 0x32534641 // "AFS2"
	stateVersion  = 2

	stateOffMagic         = 0    // uint32
	stateOffVersion       = 4    // uint32
	stateOffCreated       = 8    // [4]uint64, one bit per bucket
	stateOffDACPending    = 40   // [4]uint64, one bit per bucket with active temporary DAC
	stateOffCapTotal      = 72   // uint32, total slots with security.capability
	stateOffL2SConverting = 76   // uint32, non-zero while an l2s first-conversion runs
	stateOffL2SConvertSeq = 80   // uint32, monotonic counter bumped on every l2s conversion
	stateOffRenameEpoch   = 84   // uint32, monotonic counter bumped on every Rename
	stateOffLastScrub     = 88   // uint64, Unix seconds of last full Scrub (0 if never)
	stateOffBucketCap     = 96   // [256]uint16 packed two per uint32
	stateOffGeneration    = 608  // [256]uint32, metadata table rewrite generation
	stateOffLease         = 1632 // [256]uint32, odd while bucket writer holds EX lease
	stateOffAttrEpoch     = 2656 // [256]uint32, monotonic per-bucket attribute/link/xattr epoch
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

func (s *stateFile) flock(operation int) error {
	for {
		err := unix.Flock(int(s.file.Fd()), operation)
		if err != unix.EINTR {
			return err
		}
	}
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
	// SAFETY: page is a MAP_SHARED mapping of statePageSize bytes; 64-bit
	// fields start at multiples of eight and every word is eight-byte aligned.
	return atomic.LoadUint64((*uint64)(unsafe.Pointer(&s.page[offset])))
}

func (s *stateFile) store64(offset int, value uint64) {
	// SAFETY: same mapping and alignment argument as load64.
	atomic.StoreUint64((*uint64)(unsafe.Pointer(&s.page[offset])), value)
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

func (s *stateFile) dacPending(bucket uint8) bool {
	return s.load64(stateOffDACPending+int(bucket)/64*8)&(uint64(1)<<(bucket%64)) != 0
}

func (s *stateFile) anyDACPending() bool {
	for i := range 4 {
		if s.load64(stateOffDACPending+i*8) != 0 {
			return true
		}
	}
	return false
}

func (s *stateFile) setDACPending(bucket uint8, pending bool) {
	offset := stateOffDACPending + int(bucket)/64*8
	bit := uint64(1) << (bucket % 64)
	for {
		word := s.load64(offset)
		var next uint64
		if pending {
			next = word | bit
		} else {
			next = word &^ bit
		}
		if word == next || s.compare64(offset, word, next) {
			return
		}
	}
}

func (s *stateFile) capTotal() uint32 { return s.load32(stateOffCapTotal) }

// reconcileCapTotal heals crash-induced drift between capTotal and the sum of
// per-bucket capability counts when no bucket writer entered since each bucket
// was scrubbed.
func (s *stateFile) reconcileCapTotal(afterLease *[bucketCount]uint32, total uint32) {
	cur := s.load32(stateOffCapTotal)
	if cur == total {
		return
	}
	for i := range bucketCount {
		if s.lease(uint8(i)) != afterLease[i] {
			return
		}
	}
	s.compare32(stateOffCapTotal, cur, total)
}

// Bucket capability counts are 16-bit fields packed two per 32-bit word. A
// compare-and-swap updates one half without tearing its neighbour.
func (s *stateFile) bucketCap(bucket uint8) uint16 {
	word := s.load32(stateOffBucketCap + int(bucket)/2*4)
	if bucket%2 == 0 {
		return uint16(word)
	}
	return uint16(word >> 16)
}

func (s *stateFile) addCap(bucket uint8, delta int) {
	offset := stateOffBucketCap + int(bucket)/2*4
	shift := uint(0)
	if bucket%2 != 0 {
		shift = 16
	}
	mask := uint32(0xffff) << shift
	for {
		word := s.load32(offset)
		cur := int((word >> shift) & 0xffff)
		next := cur + delta
		if next < 0 {
			next = 0
		} else if next > 0xffff {
			next = 0xffff
		}
		if s.compare32(offset, word, word&^mask|uint32(next)<<shift) {
			break
		}
	}
	if delta > 0 {
		s.add32(stateOffCapTotal, uint32(delta))
		return
	}
	dec := uint32(-delta)
	for {
		cur := s.load32(stateOffCapTotal)
		var next uint32
		if cur > dec {
			next = cur - dec
		}
		if cur == next || s.compare32(stateOffCapTotal, cur, next) {
			return
		}
	}
}

func (s *stateFile) l2sConverting() uint32 { return s.load32(stateOffL2SConverting) }

func (s *stateFile) setL2SConverting(value uint32) { s.store32(stateOffL2SConverting, value) }

func (s *stateFile) l2sConvertSeq() uint32 { return s.load32(stateOffL2SConvertSeq) }

func (s *stateFile) bumpL2SConvertSeq() { s.add32(stateOffL2SConvertSeq, 1) }

func (s *stateFile) renameEpoch() uint32 { return s.load32(stateOffRenameEpoch) }

func (s *stateFile) bumpRenameEpoch() { s.add32(stateOffRenameEpoch, 1) }

func (s *stateFile) lastScrub() int64 { return int64(s.load64(stateOffLastScrub)) }

func (s *stateFile) setLastScrub(unixSec int64) { s.store64(stateOffLastScrub, uint64(unixSec)) }

func (s *stateFile) generation(bucket uint8) uint32 {
	return s.load32(stateOffGeneration + int(bucket)*4)
}

func (s *stateFile) bumpGeneration(bucket uint8) {
	s.store32(stateOffGeneration+int(bucket)*4, s.generation(bucket)+1)
}

// The lease sequence works like gVisor's sync.SeqCount across processes: it is
// odd while a writer holds the bucket exclusively, so an observation that sees
// the same even value before and after read a state no writer touched.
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
// shared or exclusive lease on the bucket so no live writer holds it.
func (s *stateFile) settle(bucket uint8) {
	offset := stateOffLease + int(bucket)*4
	if value := s.load32(offset); value&1 != 0 {
		s.compare32(offset, value, value+1)
	}
}

func (s *stateFile) attrEpoch(bucket uint8) uint32 {
	return s.load32(stateOffAttrEpoch + int(bucket)*4)
}

func (s *stateFile) bumpAttr(bucket uint8) {
	s.add32(stateOffAttrEpoch+int(bucket)*4, 1)
}
