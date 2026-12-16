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
// Two 64-byte copies per slot with monotonic sequence numbers and CRC32C guard
// against a writer killed mid-update: readers fall back to the intact copy.
const (
	metaPageSize = 4096
	metaSlotSize = 128
	metaMagic    = 0x324d4641 // "AFM2"
	metaVersion  = 2
	metaMinSlots = 64
	metaMaxSlots = 1 << 24
	metaMaxFile  = 1 << 31

	metaOffMagic    = 0
	metaOffVersion  = 4
	metaOffCapacity = 8
	metaOffUsed     = 12
	metaOffArena    = 16
	metaOffWaste    = 24

	// One 64-byte copy: gen, identity, attributes, checksum, blob and object.
	copyOffGen     = 0
	copyOffDev     = 8
	copyOffIno     = 16
	copyOffUID     = 24
	copyOffGID     = 28
	copyOffLinks   = 32
	copyOffFlags   = 36
	copyOffCRC     = 38
	copyOffBlob    = 40
	copyOffBlobLen = 44
	copyOffObject  = 48
	copySize       = 64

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
	m.capacity = capacity
	return nil
}

func (m *tableMapping) used() uint64 { return uint64(binary.LittleEndian.Uint32(m.data[metaOffUsed:])) }

func (m *tableMapping) arena() uint64 { return binary.LittleEndian.Uint64(m.data[metaOffArena:]) }

func (m *tableMapping) waste() uint64 { return binary.LittleEndian.Uint64(m.data[metaOffWaste:]) }

func (m *tableMapping) setUsed(value uint64) {
	binary.LittleEndian.PutUint32(m.data[metaOffUsed:], uint32(value))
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

func loadSlotGen(copyBuf []byte) uint64 {
	// SAFETY: copyBuf is a 64-byte slot copy inside a page-aligned MAP_SHARED
	// tableMapping at offset metaPageSize + index*metaSlotSize (+ copySize),
	// so copyBuf[copyOffGen] is always 8-byte aligned.
	return atomic.LoadUint64((*uint64)(unsafe.Pointer(&copyBuf[copyOffGen])))
}

func storeSlotGen(copyBuf []byte, gen uint64) {
	// SAFETY: same mapping and alignment invariant as loadSlotGen.
	atomic.StoreUint64((*uint64)(unsafe.Pointer(&copyBuf[copyOffGen])), gen)
}

func readSlotCopy(src []byte) (metaSlot, uint64, bool) {
	gen := loadSlotGen(src)
	if gen == 0 || gen&1 != 0 {
		return metaSlot{}, 0, false
	}
	sum := crc32.Checksum(src[copyOffDev:copyOffCRC], tableCRC)
	sum = crc32.Update(sum, tableCRC, src[copyOffBlob:copySize])
	if uint16(sum) != binary.LittleEndian.Uint16(src[copyOffCRC:]) {
		return metaSlot{}, 0, false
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
	return slot, gen, true
}

func encodeSlotBody(dst []byte, slot metaSlot) {
	binary.LittleEndian.PutUint64(dst[copyOffDev:], slot.dev)
	binary.LittleEndian.PutUint64(dst[copyOffIno:], slot.ino)
	binary.LittleEndian.PutUint32(dst[copyOffUID:], slot.uid)
	binary.LittleEndian.PutUint32(dst[copyOffGID:], slot.gid)
	binary.LittleEndian.PutUint32(dst[copyOffLinks:], slot.links)
	binary.LittleEndian.PutUint16(dst[copyOffFlags:], slot.flags)
	binary.LittleEndian.PutUint32(dst[copyOffBlob:], slot.blobOff)
	binary.LittleEndian.PutUint32(dst[copyOffBlobLen:], slot.blobLen)
	copy(dst[copyOffObject:copyOffObject+16], slot.object[:])
	sum := crc32.Checksum(dst[copyOffDev:copyOffCRC], tableCRC)
	sum = crc32.Update(sum, tableCRC, dst[copyOffBlob:copySize])
	binary.LittleEndian.PutUint16(dst[copyOffCRC:], uint16(sum))
}

func (m *tableMapping) readSlot(index uint64) (metaSlot, slotState) {
	at := m.slotIndex(index)
	first, firstGen, firstOK := readSlotCopy(at[:copySize])
	second, secondGen, secondOK := readSlotCopy(at[copySize:])
	if secondOK && (!firstOK || secondGen > firstGen) {
		first, firstOK = second, secondOK
	}
	if !firstOK {
		return metaSlot{}, slotUnused
	}
	if first.has(metaFlagTomb) || first.ino == 0 {
		return metaSlot{}, slotTomb
	}
	return first, slotLive
}

// storeSlot writes into the copy that is not currently authoritative, so a death
// mid-write leaves the previous value readable.
func (m *tableMapping) storeSlot(index uint64, slot metaSlot) {
	at := m.slotIndex(index)
	_, firstGen, firstOK := readSlotCopy(at[:copySize])
	_, secondGen, secondOK := readSlotCopy(at[copySize:])
	authoritative := uint64(0)
	switch {
	case firstOK && secondOK:
		authoritative = firstGen
		if secondGen > firstGen {
			authoritative = secondGen
		}
	case firstOK:
		authoritative = firstGen
	case secondOK:
		authoritative = secondGen
	}
	target := at[:copySize]
	switch {
	case firstOK && secondOK:
		if secondGen < firstGen {
			target = at[copySize:]
		}
	case firstOK:
		target = at[copySize:]
	}
	gen := authoritative + 2
	storeSlotGen(target, gen-1)
	encodeSlotBody(target, slot)
	storeSlotGen(target, gen)
}

func (m *tableMapping) clearSlot(index uint64) {
	// A tombstone keeps the probe sequence intact; Scrub or the next rewrite
	// reclaims it.
	m.storeSlot(index, metaSlot{flags: metaFlagTomb})
}

func metaHash(id fileID) uint64 {
	hash := id.dev*0x9e3779b97f4a7c15 ^ id.ino*0xc2b2ae3d27d4eb4f
	hash ^= hash >> 33
	hash *= 0xff51afd7ed558ccd
	hash ^= hash >> 33
	return hash
}

// probe follows the probe sequence for id and reports the index that holds it,
// or the reusable index where it belongs.
func (m *tableMapping) probe(id fileID) (uint64, bool) {
	mask := m.capacity - 1
	tomb := uint64(0)
	hasTomb := false
	for step := range m.capacity {
		index := (metaHash(id) + step) & mask
		slot, state := m.readSlot(index)
		switch state {
		case slotUnused:
			if hasTomb {
				return tomb, false
			}
			return index, false
		case slotTomb:
			if !hasTomb {
				tomb, hasTomb = index, true
			}
		case slotLive:
			if slot.dev == id.dev && slot.ino == id.ino {
				return index, true
			}
		}
	}
	return tomb, false
}

func (m *tableMapping) tombstones() uint64 {
	var count uint64
	for i := range m.capacity {
		if _, state := m.readSlot(i); state == slotTomb {
			count++
		}
	}
	return count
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
	index, exists := m.probe(id)
	if !exists {
		return metaSlot{}, false, nil
	}
	slot, state := m.readSlot(index)
	if state != slotLive {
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
		index, exists := m.probe(id)
		if !exists {
			return metaSlot{}, false, nil
		}
		prev, state := m.readSlot(index)
		if state == slotLive {
			m.setWaste(m.waste() + uint64(prev.blobLen))
		}
		m.clearSlot(index)
		if used := m.used(); used > 0 {
			m.setUsed(used - 1)
		}
		return prev, state == slotLive, nil
	}
	if err := t.ensure(len(blob)); err != nil {
		return metaSlot{}, false, err
	}
	m := t.current()
	index, exists := m.probe(id)
	var prev metaSlot
	if !exists {
		if _, state := m.readSlot(index); state == slotLive {
			return metaSlot{}, false, unix.ENOSPC
		}
	} else {
		var state slotState
		prev, state = m.readSlot(index)
		if state == slotLive {
			m.setWaste(m.waste() + uint64(prev.blobLen))
		} else {
			exists = false
		}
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

// ensure creates or grows the table so that one more live slot and the given
// blob fit. The caller holds the bucket lease exclusively.
func (t *bucketTable) ensure(blobLen int) error {
	if err := t.attach(); err != nil {
		return err
	}
	m := t.current()
	if m == nil {
		return t.create(metaMinSlots)
	}
	capacity := m.capacity
	if (m.used()+1)*4 > capacity*3 {
		capacity *= 2
		if capacity > metaMaxSlots {
			return unix.ENOSPC
		}
	}
	need := m.arena() + uint64(blobLen)
	if capacity == m.capacity && need <= uint64(len(m.data)) {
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
