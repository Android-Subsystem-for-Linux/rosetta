//go:build linux || android

package decorfs

import (
	"encoding/binary"
	"hash/crc32"
	"sync/atomic"
	"unsafe"

	"golang.org/x/sys/unix"
)

// Guest metadata lives in one mapped file per bucket. Ownership, guest xattrs
// and the emulated link count share a slot because one bucket lock serializes
// every writer that can change any of them.
//
// Two 64-byte copies per slot with wrapping uint32 sequence numbers and full
// 32-bit CRC32C guard against a writer killed mid-update: readers fall back to
// the intact copy.
const (
	metaPageSize = 4096
	metaSlotSize = 128
	metaMagic    = 0x324d4641 // "AFM2"
	metaVersion  = 3
	metaMinSlots = 64
	metaMaxSlots = 1 << 22
	metaMaxFile  = 1 << 31

	metaOffMagic    = 0
	metaOffVersion  = 4
	metaOffCapacity = 8
	metaOffUsed     = 12
	metaOffArena    = 16
	metaOffWaste    = 24
	metaOffTombs    = 32

	// One 64-byte copy: 32-bit generation, full 32-bit CRC32C over [8..64),
	// 8-byte-aligned dev/ino identity, attributes, 2 reserved bytes, blob and object.
	copyOffGen      = 0
	copyOffCRC      = 4
	copyOffDev      = 8
	copyOffIno      = 16
	copyOffUID      = 24
	copyOffGID      = 28
	copyOffLinks    = 32
	copyOffFlags    = 36
	copyOffReserved = 38
	copyOffBlob     = 40
	copyOffBlobLen  = 44
	copyOffObject   = 48
	copySize        = 64

	// Guest uid/gid overrides exist only when the value differs from what the
	// host inode already reports, so an ordinary root-owned file needs no slot.
	metaFlagUID   uint16 = 1 << 0
	metaFlagGID   uint16 = 1 << 1
	metaFlagCap   uint16 = 1 << 2
	metaFlagXattr uint16 = 1 << 3
	metaFlagTomb  uint16 = 1 << 15

	arenaHeadroom = 1 << 20
)

var tableCRC = crc32.MakeTable(crc32.Castagnoli)

type metaSlot struct {
	dev, ino uint64
	uid, gid uint32
	links    uint32
	flags    uint16
	blobOff  uint32
	blobLen  uint32
	object   [16]byte
}

func (s metaSlot) has(flag uint16) bool { return s.flags&flag != 0 }

func (m *tableMapping) validate() error {
	if len(m.data) < metaPageSize {
		return unix.EIO
	}
	if binary.LittleEndian.Uint32(m.data[metaOffMagic:]) != metaMagic {
		return unix.EIO
	}
	if binary.LittleEndian.Uint32(m.data[metaOffVersion:]) != metaVersion {
		return unix.EIO
	}
	capacity := uint64(binary.LittleEndian.Uint32(m.data[metaOffCapacity:]))
	if capacity < metaMinSlots || capacity > metaMaxSlots || capacity&(capacity-1) != 0 {
		return unix.EIO
	}
	if metaPageSize+int(capacity)*metaSlotSize > len(m.data) {
		return unix.EIO
	}
	arena := binary.LittleEndian.Uint64(m.data[metaOffArena:])
	if arena < uint64(metaPageSize)+capacity*metaSlotSize || arena > uint64(len(m.data)) {
		return unix.EIO
	}
	if uint64(binary.LittleEndian.Uint32(m.data[metaOffUsed:])) > capacity {
		return unix.EIO
	}
	if uint64(binary.LittleEndian.Uint32(m.data[metaOffTombs:])) > capacity {
		return unix.EIO
	}
	m.capacity = capacity
	return nil
}

func (m *tableMapping) used() uint64 { return uint64(binary.LittleEndian.Uint32(m.data[metaOffUsed:])) }

func (m *tableMapping) tombs() uint64 {
	return uint64(binary.LittleEndian.Uint32(m.data[metaOffTombs:]))
}

func (m *tableMapping) arena() uint64 { return binary.LittleEndian.Uint64(m.data[metaOffArena:]) }

func (m *tableMapping) waste() uint64 { return binary.LittleEndian.Uint64(m.data[metaOffWaste:]) }

func (m *tableMapping) setUsed(value uint64) {
	binary.LittleEndian.PutUint32(m.data[metaOffUsed:], uint32(value))
}

func (m *tableMapping) setTombs(value uint64) {
	binary.LittleEndian.PutUint32(m.data[metaOffTombs:], uint32(value))
}

func (m *tableMapping) setArena(value uint64) {
	binary.LittleEndian.PutUint64(m.data[metaOffArena:], value)
}

func (m *tableMapping) setWaste(value uint64) {
	binary.LittleEndian.PutUint64(m.data[metaOffWaste:], value)
}

// liveBytes is what the arena would occupy after compaction.
func (m *tableMapping) liveBytes() uint64 {
	base := uint64(metaPageSize) + m.capacity*metaSlotSize
	if m.arena() < base+m.waste() {
		return 0
	}
	return m.arena() - base - m.waste()
}

func (m *tableMapping) slotIndex(index uint64) []byte {
	at := metaPageSize + index*metaSlotSize
	return m.data[at : at+metaSlotSize]
}

func (m *tableMapping) blob(off, length uint32) []byte {
	if length == 0 {
		return nil
	}
	start := uint64(off)
	if start+uint64(length) > uint64(len(m.data)) {
		return nil
	}
	return m.data[start : start+uint64(length)]
}

// slotState distinguishes a live slot from a tombstone (probed past) and from a
// slot that was never used (ends the probe).
type slotState int

const (
	slotUnused slotState = iota
	slotLive
	slotTomb
)

func loadSlotGen(copyBuf []byte) uint32 {
	// SAFETY: copyBuf is a 64-byte slot copy inside a page-aligned MAP_SHARED
	// tableMapping at offset metaPageSize + index*metaSlotSize (+ copySize),
	// so copyBuf[copyOffGen] is always 4-byte aligned.
	return atomic.LoadUint32((*uint32)(unsafe.Pointer(&copyBuf[copyOffGen])))
}

func storeSlotGen(copyBuf []byte, gen uint32) {
	// SAFETY: same mapping and alignment invariant as loadSlotGen.
	atomic.StoreUint32((*uint32)(unsafe.Pointer(&copyBuf[copyOffGen])), gen)
}

func nextSlotGen(authoritative uint32) uint32 {
	gen := authoritative + 2
	if gen == 0 {
		return 2
	}
	return gen
}

func verifySlotCopy(src []byte) (metaSlot, bool) {
	if crc32.Checksum(src[copyOffDev:copySize], tableCRC) != binary.LittleEndian.Uint32(src[copyOffCRC:]) {
		return metaSlot{}, false
	}
	slot := metaSlot{
		dev:     binary.LittleEndian.Uint64(src[copyOffDev:]),
		ino:     binary.LittleEndian.Uint64(src[copyOffIno:]),
		uid:     binary.LittleEndian.Uint32(src[copyOffUID:]),
		gid:     binary.LittleEndian.Uint32(src[copyOffGID:]),
		links:   binary.LittleEndian.Uint32(src[copyOffLinks:]),
		flags:   binary.LittleEndian.Uint16(src[copyOffFlags:]),
		blobOff: binary.LittleEndian.Uint32(src[copyOffBlob:]),
		blobLen: binary.LittleEndian.Uint32(src[copyOffBlobLen:]),
	}
	copy(slot.object[:], src[copyOffObject:copyOffObject+16])
	return slot, true
}

// selectSlotCopy validates the copy with the newer valid generation first and
// only checks the older copy if the newer copy fails CRC validation. Even
// non-zero uint32 generations are ordered by signed modular difference so
// wraparound across 2^32 (skipping 0) stays ABA-free.
func selectSlotCopy(at []byte) (metaSlot, uint32, bool, bool) {
	first, second := at[:copySize], at[copySize:]
	g0 := loadSlotGen(first)
	g1 := loadSlotGen(second)
	v0 := g0 != 0 && g0&1 == 0
	v1 := g1 != 0 && g1&1 == 0
	if !v0 && !v1 {
		return metaSlot{}, 0, false, false
	}
	if v1 && (!v0 || int32(g1-g0) > 0) {
		if slot, ok := verifySlotCopy(second); ok {
			return slot, g1, true, true
		}
		if v0 {
			if slot, ok := verifySlotCopy(first); ok {
				return slot, g0, false, true
			}
		}
		return metaSlot{}, 0, false, false
	}
	if slot, ok := verifySlotCopy(first); ok {
		return slot, g0, false, true
	}
	if v1 {
		if slot, ok := verifySlotCopy(second); ok {
			return slot, g1, true, true
		}
	}
	return metaSlot{}, 0, false, false
}

func encodeSlotBody(dst []byte, slot metaSlot) {
	binary.LittleEndian.PutUint64(dst[copyOffDev:], slot.dev)
	binary.LittleEndian.PutUint64(dst[copyOffIno:], slot.ino)
	binary.LittleEndian.PutUint32(dst[copyOffUID:], slot.uid)
	binary.LittleEndian.PutUint32(dst[copyOffGID:], slot.gid)
	binary.LittleEndian.PutUint32(dst[copyOffLinks:], slot.links)
	binary.LittleEndian.PutUint16(dst[copyOffFlags:], slot.flags)
	binary.LittleEndian.PutUint16(dst[copyOffReserved:], 0)
	binary.LittleEndian.PutUint32(dst[copyOffBlob:], slot.blobOff)
	binary.LittleEndian.PutUint32(dst[copyOffBlobLen:], slot.blobLen)
	copy(dst[copyOffObject:copyOffObject+16], slot.object[:])
	sum := crc32.Checksum(dst[copyOffDev:copySize], tableCRC)
	binary.LittleEndian.PutUint32(dst[copyOffCRC:], sum)
}

func (m *tableMapping) readSlot(index uint64) (metaSlot, slotState) {
	slot, _, _, ok := selectSlotCopy(m.slotIndex(index))
	if !ok {
		return metaSlot{}, slotUnused
	}
	if slot.has(metaFlagTomb) || slot.ino == 0 {
		return metaSlot{}, slotTomb
	}
	return slot, slotLive
}

// storeSlot writes into the copy that is not currently authoritative, so a death
// mid-write leaves the previous value readable.
func (m *tableMapping) storeSlot(index uint64, slot metaSlot) {
	at := m.slotIndex(index)
	_, authoritative, secondCopy, ok := selectSlotCopy(at)
	target := at[:copySize]
	if ok && !secondCopy {
		target = at[copySize:]
	}
	gen := nextSlotGen(authoritative)
	storeSlotGen(target, gen-1)
	memoryFenceWrites()
	encodeSlotBody(target, slot)
	storeSlotGen(target, gen)
}

func (m *tableMapping) clearSlot(index uint64) {
	// A tombstone keeps the probe sequence intact; ensure() rehashes before
	// tombstones degrade probe length, and Scrub shrinks mostly-empty tables.
	m.storeSlot(index, metaSlot{flags: metaFlagTomb})
}

func metaHash(id fileID) uint64 {
	hash := id.dev*0x9e3779b97f4a7c15 ^ id.ino*0xc2b2ae3d27d4eb4f
	hash ^= hash >> 33
	hash *= 0xff51afd7ed558ccd
	hash ^= hash >> 33
	return hash
}

// probe follows the probe sequence for id. When id is present, it returns
// (index, slot, slotLive, true). Otherwise it returns the reusable index where
// id belongs along with its state (slotTomb or slotUnused) and false, or
// (0, {}, slotLive, false) only if every slot in the table is live.
func (m *tableMapping) probe(id fileID) (uint64, metaSlot, slotState, bool) {
	mask := m.capacity - 1
	tomb := uint64(0)
	hasTomb := false
	for step := range m.capacity {
		index := (metaHash(id) + step) & mask
		slot, state := m.readSlot(index)
		switch state {
		case slotUnused:
			if hasTomb {
				return tomb, metaSlot{}, slotTomb, false
			}
			return index, metaSlot{}, slotUnused, false
		case slotTomb:
			if !hasTomb {
				tomb, hasTomb = index, true
			}
		case slotLive:
			if slot.dev == id.dev && slot.ino == id.ino {
				return index, slot, slotLive, true
			}
		}
	}
	if hasTomb {
		return tomb, metaSlot{}, slotTomb, false
	}
	return 0, metaSlot{}, slotLive, false
}

// slot returns the live slot for id. The caller holds the bucket lease or an
// active observation.
func (t *bucketTable) slot(id fileID) (metaSlot, bool, error) {
	if err := t.attach(); err != nil {
		return metaSlot{}, false, err
	}
	m := t.current()
	if m == nil {
		return metaSlot{}, false, nil
	}
	_, slot, _, exists := m.probe(id)
	if !exists {
		return metaSlot{}, false, nil
	}
	return slot, true, nil
}

// put stores slot under id and reports the previous live slot if any. A nil
// blob keeps the current value, an empty non-nil blob removes it, and remove
// tombstones the slot. The caller holds the bucket lease exclusively.
func (t *bucketTable) put(id fileID, slot metaSlot, blob []byte, remove bool) (metaSlot, bool, error) {
	if remove {
		if err := t.attach(); err != nil {
			return metaSlot{}, false, err
		}
		m := t.current()
		if m == nil {
			return metaSlot{}, false, nil
		}
		index, prev, _, exists := m.probe(id)
		if !exists {
			return metaSlot{}, false, nil
		}
		m.setWaste(m.waste() + uint64(prev.blobLen))
		m.clearSlot(index)
		if used := m.used(); used > 0 {
			m.setUsed(used - 1)
		}
		m.setTombs(m.tombs() + 1)
		return prev, true, nil
	}
	if err := t.ensure(len(blob)); err != nil {
		return metaSlot{}, false, err
	}
	m := t.current()
	index, prev, state, exists := m.probe(id)
	if !exists && state == slotLive {
		return metaSlot{}, false, unix.ENOSPC
	}
	if exists {
		m.setWaste(m.waste() + uint64(prev.blobLen))
	}
	if blob != nil {
		if len(blob) == 0 {
			slot.blobOff, slot.blobLen = 0, 0
		} else {
			off, err := t.appendBlob(blob)
			if err != nil {
				return metaSlot{}, false, err
			}
			slot.blobOff, slot.blobLen = off, uint32(len(blob))
		}
	}
	slot.dev, slot.ino = id.dev, id.ino
	m.storeSlot(index, slot)
	if !exists {
		if state == slotTomb {
			if tombs := m.tombs(); tombs > 0 {
				m.setTombs(tombs - 1)
			}
		}
		m.setUsed(m.used() + 1)
	}
	return prev, exists, nil
}

func (t *bucketTable) appendBlob(blob []byte) (uint32, error) {
	m := t.current()
	off := m.arena()
	end := off + uint64(len(blob))
	if end > uint64(len(m.data)) {
		return 0, unix.ENOSPC
	}
	copy(m.data[off:end], blob)
	m.setArena(end)
	return uint32(off), nil
}

// ensure creates, compacts, or grows the table so that occupied slots
// (live + tombstones) never exceed 3/4 capacity and the given blob fits.
// When tombstones trigger a rehash, capacity doubles only if live slots exceed
// half capacity, guaranteeing at least capacity/4 free slots after every
// rewrite so delete/create churn stays O(1) amortized without thrashing.
// The caller holds the bucket lease exclusively.
func (t *bucketTable) ensure(blobLen int) error {
	if err := t.attach(); err != nil {
		return err
	}
	m := t.current()
	if m == nil {
		return t.create(metaMinSlots)
	}
	used := m.used()
	tombs := m.tombs()
	capacity := m.capacity
	rehash := (used+tombs+1)*4 > capacity*3
	if rehash && (used+1)*2 > capacity {
		if capacity < metaMaxSlots {
			capacity *= 2
		} else if (used+1)*4 > capacity*3 {
			return unix.ENOSPC
		}
	}
	need := m.arena() + uint64(blobLen)
	if !rehash && capacity == m.capacity && need <= uint64(len(m.data)) {
		return nil
	}
	return t.rewrite(capacity, tableSize(capacity, m.liveBytes()+uint64(blobLen)+arenaHeadroom))
}

// create publishes the first table of a bucket. The rename inside rewrite is the
// commit point; the generation moves before the created bit so a reader that sees
// the bit always maps a table with a matching generation.
func (t *bucketTable) create(capacity uint64) error {
	if err := t.rewrite(capacity, tableSize(capacity, arenaHeadroom)); err != nil {
		return err
	}
	t.state.markCreated(t.index)
	return nil
}

func tableSize(capacity, arena uint64) int64 {
	size := uint64(metaPageSize) + capacity*metaSlotSize + arena
	if size > metaMaxFile {
		size = metaMaxFile
	}
	return int64((size + metaPageSize - 1) &^ (metaPageSize - 1))
}
