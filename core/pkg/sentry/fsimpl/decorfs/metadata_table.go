//go:build linux || android

package decorfs

import (
	"encoding/binary"
	"errors"
	"hash/crc32"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"

	"golang.org/x/sys/unix"
)

// Guest metadata lives in one mapped file per bucket. Ownership, guest xattrs
// and the emulated link count share a slot because they share a lease: one
// bucket lock already serializes every writer that can change any of them.
//
// All slot access happens under that lease. The two copies inside a slot and
// their sequence numbers exist for the one case the lease cannot cover: a
// writer that dies in the middle of an update. Readers then fall back to the
// copy that was complete instead of losing a value that was already committed.
const (
	metaPageSize   = 4096
	metaSlotSize   = 128
	metaSlotCopy   = 64
	metaMagic      = 0x314d4641 // "AFM1"
	metaVersion    = 1
	metaRecordMax  = 8
	metaRecordSize = 160
	metaRecordBase = 64
	metaMinSlots   = 64
	metaMaxSlots   = 1 << 24
	metaMaxFile    = 1 << 31

	metaOffMagic    = 0
	metaOffVersion  = 4
	metaOffCapacity = 8
	metaOffUsed     = 12
	metaOffArena    = 16
	metaOffWaste    = 24
	metaHeaderEnd   = metaRecordBase + metaRecordMax*metaRecordSize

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
	// host inode already reports, so a file owned by the app has no slot at all.
	metaFlagUID    uint16 = 1 << 0
	metaFlagGID    uint16 = 1 << 1
	metaFlagObject uint16 = 1 << 2
	metaFlagTomb   uint16 = 1 << 15

	// The arena holds guest xattr values and the strings a decision record
	// needs, so a record never has to truncate a locator.
	arenaHeadroom = 1 << 20
)

var tableCRC = crc32.MakeTable(crc32.Castagnoli)

// tableFault injects storage failures in tests; production leaves it nil.
var tableFault func(point string) error

func faultAt(point string) error {
	if tableFault == nil {
		return nil
	}
	return tableFault(point)
}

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

// tableMapping is immutable once published. A rewrite replaces the whole value
// and bumps the shared generation, so a reader either keeps using the mapping it
// validated or notices the change and attaches again.
type tableMapping struct {
	file       *os.File
	data       []byte
	capacity   uint64
	generation uint32
}

type bucketTable struct {
	dir   string
	path  string
	index uint8
	state *stateFile

	mu      sync.Mutex
	mapping atomic.Pointer[tableMapping]
	absent  atomic.Bool
	// retired keeps replaced mappings mapped until close: readers hold a raw
	// pointer across the lease, so unmapping on generation change would fault.
	retired []*tableMapping
}

func newBucketTable(dir string, index uint8, state *stateFile) *bucketTable {
	return &bucketTable{dir: dir, path: filepath.Join(dir, "m"), index: index, state: state}
}

func (t *bucketTable) current() *tableMapping { return t.mapping.Load() }

func (t *bucketTable) close() error {
	t.mu.Lock()
	defer t.mu.Unlock()
	var failure error
	if m := t.mapping.Swap(nil); m != nil {
		failure = errors.Join(failure, m.close())
	}
	for _, m := range t.retired {
		failure = errors.Join(failure, m.close())
	}
	t.retired = nil
	return failure
}

func (m *tableMapping) close() error {
	var failure error
	if m.data != nil {
		failure = unix.Munmap(m.data)
		m.data = nil
	}
	if m.file != nil {
		failure = errors.Join(failure, m.file.Close())
		m.file = nil
	}
	return failure
}

// refresh re-attaches when another process rewrote the table. The common path is
// one atomic load; the mutex is only taken after a generation change.
func (t *bucketTable) refresh() error {
	m := t.mapping.Load()
	if m == nil || m.generation == t.state.generation(t.index) {
		return nil
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if current := t.mapping.Load(); current != nil && current.generation != t.state.generation(t.index) {
		t.mapping.Store(nil)
		t.retired = append(t.retired, current)
	}
	return t.attachLocked()
}

// attach maps the table under a bucket or exclusive namespace lease.
func (t *bucketTable) attach() error {
	if t.mapping.Load() != nil {
		return t.refresh()
	}
	// After a confirmed ENOENT, a table usable by a writer must have been
	// published by rewrite (generation) or opened by attachLocked (created).
	if t.absent.Load() && !t.state.created(t.index) && t.state.generation(t.index) == 0 {
		return nil
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.attachLocked()
}

func (t *bucketTable) attachLocked() error {
	if t.mapping.Load() != nil {
		return nil
	}
	mapping, err := t.open()
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			t.absent.Store(true)
			return nil
		}
		return err
	}
	// The file is authoritative: a lost created bit must not hide a table that
	// still holds every owner and xattr of this bucket.
	t.state.markCreated(t.index)
	mapping.generation = t.state.generation(t.index)
	t.mapping.Store(mapping)
	return nil
}

func (t *bucketTable) open() (*tableMapping, error) {
	file, err := os.OpenFile(t.path, os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	info, err := file.Stat()
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	size := info.Size()
	if size < metaPageSize || size > metaMaxFile {
		_ = file.Close()
		return nil, unix.EIO
	}
	data, err := unix.Mmap(int(file.Fd()), 0, int(size), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	mapping := &tableMapping{file: file, data: data}
	if err := mapping.validate(); err != nil {
		_ = mapping.close()
		return nil, err
	}
	return mapping, nil
}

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

func readSlotCopy(src []byte) (metaSlot, uint64, bool) {
	gen := binary.LittleEndian.Uint64(src[copyOffGen:])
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
	binary.LittleEndian.PutUint64(target[copyOffGen:], gen-1)
	encodeSlotBody(target, slot)
	binary.LittleEndian.PutUint64(target[copyOffGen:], gen)
}

func (m *tableMapping) clearSlot(index uint64) {
	// A tombstone keeps the probe sequence intact; the space is reclaimed by the
	// next rewrite instead of by shifting neighbours.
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
// or the reusable index where it belongs. Every insertion must use this path:
// placing a key anywhere else hides it behind an unused slot.
func (m *tableMapping) probe(id fileID) (uint64, bool) {
	mask := m.capacity - 1
	tomb := uint64(0)
	hasTomb := false
	for step := uint64(0); step < m.capacity; step++ {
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

// slot returns the live slot for id. The caller holds the bucket lease.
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

// put stores slot under id. A nil blob keeps the current value, an empty non-nil
// blob removes it, and remove tombstones the slot. The caller holds the bucket
// lease exclusively.
func (t *bucketTable) put(id fileID, slot metaSlot, blob []byte, remove bool) error {
	if err := faultAt("slot-write"); err != nil {
		return err
	}
	if remove {
		if err := t.attach(); err != nil {
			return err
		}
		m := t.current()
		if m == nil {
			return nil
		}
		index, exists := m.probe(id)
		if !exists {
			return nil
		}
		if live, state := m.readSlot(index); state == slotLive {
			m.setWaste(m.waste() + uint64(live.blobLen))
		}
		m.clearSlot(index)
		if used := m.used(); used > 0 {
			m.setUsed(used - 1)
		}
		t.state.bumpSeq(t.index)
		return nil
	}
	if err := t.ensure(len(blob)); err != nil {
		return err
	}
	m := t.current()
	if m == nil {
		return unix.EIO
	}
	index, exists := m.probe(id)
	if !exists {
		if _, state := m.readSlot(index); state == slotLive {
			return unix.ENOSPC
		}
	}
	if exists {
		if live, state := m.readSlot(index); state == slotLive {
			m.setWaste(m.waste() + uint64(live.blobLen))
		}
	}
	if blob != nil {
		if len(blob) == 0 {
			slot.blobOff, slot.blobLen = 0, 0
		} else {
			off, err := t.appendBlob(blob)
			if err != nil {
				return err
			}
			slot.blobOff, slot.blobLen = off, uint32(len(blob))
		}
	}
	slot.dev, slot.ino = id.dev, id.ino
	m.storeSlot(index, slot)
	if !exists {
		m.setUsed(m.used() + 1)
	}
	t.state.bumpSeq(t.index)
	return nil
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
	if t.mapping.Load() == nil {
		if err := t.attach(); err != nil {
			return err
		}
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

// rewrite writes a compacted table next to the current one and renames it into
// place. Tombstones and arena waste are dropped, so this is also compaction.
func (t *bucketTable) rewrite(capacity uint64, size int64) error {
	if err := faultAt("rewrite"); err != nil {
		return err
	}
	type entry struct {
		slot metaSlot
		blob []byte
	}
	var entries []entry
	var records []decisionRecord
	if m := t.current(); m != nil {
		for index := uint64(0); index < m.capacity; index++ {
			slot, state := m.readSlot(index)
			if state != slotLive {
				continue
			}
			entries = append(entries, entry{slot: slot, blob: m.blob(slot.blobOff, slot.blobLen)})
		}
		records = m.records()
	}
	if uint64(len(entries)) > capacity*3/4 {
		return unix.ENOSPC
	}
	temp := t.path + ".new"
	_ = os.Remove(temp)
	file, err := os.OpenFile(temp, os.O_RDWR|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	failure := func(cause error) error {
		_ = file.Close()
		_ = os.Remove(temp)
		return cause
	}
	if err := file.Truncate(size); err != nil {
		return failure(err)
	}
	data, err := unix.Mmap(int(file.Fd()), 0, int(size), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		return failure(err)
	}
	next := &tableMapping{file: file, data: data, capacity: capacity}
	binary.LittleEndian.PutUint32(data[metaOffMagic:], metaMagic)
	binary.LittleEndian.PutUint32(data[metaOffVersion:], metaVersion)
	binary.LittleEndian.PutUint32(data[metaOffCapacity:], uint32(capacity))
	arena := uint64(metaPageSize) + capacity*metaSlotSize
	next.setArena(arena)
	next.setWaste(0)
	for _, item := range entries {
		index, exists := next.probe(fileID{dev: item.slot.dev, ino: item.slot.ino})
		if exists {
			_ = next.close()
			return failure(unix.EIO)
		}
		slot := item.slot
		if len(item.blob) != 0 {
			if arena+uint64(len(item.blob)) > uint64(len(data)) {
				_ = next.close()
				return failure(unix.ENOSPC)
			}
			slot.blobOff = uint32(arena)
			slot.blobLen = uint32(len(item.blob))
			copy(data[arena:], item.blob)
			arena += uint64(len(item.blob))
		} else {
			slot.blobOff, slot.blobLen = 0, 0
		}
		next.storeSlot(index, slot)
		next.setUsed(next.used() + 1)
	}
	for _, record := range records {
		if _, err := next.writeRecordSlot(record, &arena); err != nil {
			_ = next.close()
			return failure(err)
		}
	}
	next.setArena(arena)
	if err := unix.Fsync(int(file.Fd())); err != nil {
		_ = next.close()
		return failure(err)
	}
	if err := os.Rename(temp, t.path); err != nil {
		_ = next.close()
		return failure(err)
	}
	t.state.bumpGeneration(t.index)
	next.generation = t.state.generation(t.index)
	t.mu.Lock()
	old := t.mapping.Swap(next)
	if old != nil {
		t.retired = append(t.retired, old)
	}
	t.mu.Unlock()
	return syncDir(t.dir)
}

func syncDir(path string) error {
	fd, err := unix.Open(path, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		return err
	}
	defer func() { _ = unix.Close(fd) }()
	return unix.Fsync(fd)
}
