//go:build linux || android

package decorfs

import (
	"encoding/binary"
	"hash/crc32"

	"golang.org/x/sys/unix"
)

// A decision record is the only thing that survives a crash in the middle of a
// namespace change. It is bounded: eight fixed slots per bucket, strings in the
// shared arena. There is no committed bit; recovery inspects the host namespace
// and the slot and applies the branch that matches what it observes.
const (
	recordOffKind        = 0
	recordOffMode        = 4
	recordOffCount       = 8
	recordOffID          = 16
	recordOffParent      = 24
	recordOffSource      = 40
	recordOffSourceEntry = 56
	recordOffOriginal    = 72
	recordOffCreated     = 88
	recordOffObject      = 104
	recordOffPath        = 120
	recordOffSrcPath     = 128
	recordOffName        = 136
	recordOffSrcName     = 144
	recordOffCRC         = 156
)

type decisionRecord struct {
	kind        uint8
	mode        uint32
	count       uint32
	id          uint64
	object      [16]byte
	parent      fileID
	source      fileID
	sourceEntry fileID
	original    fileID
	created     fileID
	path        string
	sourcePath  string
	name        string
	sourceName  string
}

func (m *tableMapping) recordAt(index int) []byte {
	at := metaRecordBase + index*metaRecordSize
	return m.data[at : at+metaRecordSize]
}

func putFileID(dst []byte, offset int, id fileID) {
	binary.LittleEndian.PutUint64(dst[offset:], id.dev)
	binary.LittleEndian.PutUint64(dst[offset+8:], id.ino)
}

func readFileID(src []byte, offset int) fileID {
	return fileID{
		dev: binary.LittleEndian.Uint64(src[offset:]),
		ino: binary.LittleEndian.Uint64(src[offset+8:]),
	}
}

func readRecord(src []byte, arena []byte) (decisionRecord, bool) {
	checksum := binary.LittleEndian.Uint32(src[recordOffCRC:])
	if checksum == 0 || checksum != crc32.Checksum(src[:recordOffCRC], tableCRC) {
		return decisionRecord{}, false
	}
	record := decisionRecord{
		kind:        src[recordOffKind],
		mode:        binary.LittleEndian.Uint32(src[recordOffMode:]),
		count:       binary.LittleEndian.Uint32(src[recordOffCount:]),
		id:          binary.LittleEndian.Uint64(src[recordOffID:]),
		parent:      readFileID(src, recordOffParent),
		source:      readFileID(src, recordOffSource),
		sourceEntry: readFileID(src, recordOffSourceEntry),
		original:    readFileID(src, recordOffOriginal),
		created:     readFileID(src, recordOffCreated),
	}
	copy(record.object[:], src[recordOffObject:recordOffObject+16])
	var ok bool
	if record.path, ok = readArenaString(src, arena, recordOffPath); !ok {
		return decisionRecord{}, false
	}
	if record.sourcePath, ok = readArenaString(src, arena, recordOffSrcPath); !ok {
		return decisionRecord{}, false
	}
	if record.name, ok = readArenaString(src, arena, recordOffName); !ok {
		return decisionRecord{}, false
	}
	if record.sourceName, ok = readArenaString(src, arena, recordOffSrcName); !ok {
		return decisionRecord{}, false
	}
	if record.id == 0 || record.kind == 0 {
		return decisionRecord{}, false
	}
	return record, true
}

func readArenaString(src, arena []byte, offset int) (string, bool) {
	start := uint64(binary.LittleEndian.Uint32(src[offset:]))
	length := uint64(binary.LittleEndian.Uint32(src[offset+4:]))
	if length == 0 {
		return "", true
	}
	if start+length > uint64(len(arena)) {
		return "", false
	}
	return string(arena[start : start+length]), true
}

func writeArenaString(dst []byte, arena *uint64, value string) (uint64, uint64, error) {
	start := *arena
	length := uint64(len(value))
	if length == 0 {
		return 0, 0, nil
	}
	if start+length > uint64(len(dst)) {
		return 0, 0, unix.ENOSPC
	}
	copy(dst[start:start+length], value)
	*arena = start + length
	return start, length, nil
}

func setArenaString(dst []byte, offset int, start, length uint64) {
	binary.LittleEndian.PutUint32(dst[offset:], uint32(start))
	binary.LittleEndian.PutUint32(dst[offset+4:], uint32(length))
}

// writeRecordSlot encodes record into one free slot and appends its strings to
// the arena. The body is written before the checksum, so a torn write reads as
// an empty slot rather than as a half record.
func (m *tableMapping) writeRecordSlot(record decisionRecord, arena *uint64) (int, error) {
	index := -1
	for candidate := 0; candidate < metaRecordMax; candidate++ {
		if binary.LittleEndian.Uint32(m.recordAt(candidate)[recordOffCRC:]) == 0 {
			index = candidate
			break
		}
	}
	if index < 0 {
		return -1, unix.EIO
	}
	dst := m.recordAt(index)
	clear(dst)
	dst[recordOffKind] = record.kind
	binary.LittleEndian.PutUint32(dst[recordOffMode:], record.mode)
	binary.LittleEndian.PutUint32(dst[recordOffCount:], record.count)
	binary.LittleEndian.PutUint64(dst[recordOffID:], record.id)
	putFileID(dst, recordOffParent, record.parent)
	putFileID(dst, recordOffSource, record.source)
	putFileID(dst, recordOffSourceEntry, record.sourceEntry)
	putFileID(dst, recordOffOriginal, record.original)
	putFileID(dst, recordOffCreated, record.created)
	copy(dst[recordOffObject:recordOffObject+16], record.object[:])
	for _, item := range [...]struct {
		offset int
		value  string
	}{
		{recordOffPath, record.path},
		{recordOffSrcPath, record.sourcePath},
		{recordOffName, record.name},
		{recordOffSrcName, record.sourceName},
	} {
		start, length, err := writeArenaString(m.data, arena, item.value)
		if err != nil {
			return -1, err
		}
		setArenaString(dst, item.offset, start, length)
	}
	binary.LittleEndian.PutUint32(dst[recordOffCRC:], crc32.Checksum(dst[:recordOffCRC], tableCRC))
	return index, nil
}

func (m *tableMapping) readRecord(index int) (decisionRecord, bool) {
	return readRecord(m.recordAt(index), m.data)
}

func (m *tableMapping) records() []decisionRecord {
	var result []decisionRecord
	for index := 0; index < metaRecordMax; index++ {
		if record, ok := m.readRecord(index); ok {
			result = append(result, record)
		}
	}
	return result
}

// allocRecord writes a live record and publishes it through the pending count so
// readers notice a bucket they must drain.
func (t *bucketTable) allocRecord(record decisionRecord) (int, error) {
	if err := faultAt("record-write"); err != nil {
		return -1, err
	}
	if t.state.pending(t.index) == ^uint16(0) {
		return -1, unix.EIO
	}
	arena := len(record.path) + len(record.sourcePath) + len(record.name) + len(record.sourceName)
	if err := t.ensure(arena); err != nil {
		return -1, err
	}
	m := t.current()
	offset := m.arena()
	slot, err := m.writeRecordSlot(record, &offset)
	if err != nil {
		return -1, err
	}
	m.setArena(offset)
	t.state.setPending(t.index, t.state.pending(t.index)+1)
	return slot, nil
}

func (t *bucketTable) record(index int) (decisionRecord, bool) {
	m := t.current()
	if m == nil || index < 0 || index >= metaRecordMax {
		return decisionRecord{}, false
	}
	return m.readRecord(index)
}

// clearRecordByID removes this bucket's copy of a decision. A rewrite can move
// records between slots, so the identity is the only stable handle. The checksum
// is cleared first: a crash in the middle leaves an invalid slot, never the
// previous record made valid again.
func (t *bucketTable) clearRecordByID(id uint64) error {
	if err := faultAt("record-clear"); err != nil {
		return err
	}
	if err := t.attach(); err != nil {
		return err
	}
	m := t.current()
	if m == nil {
		return nil
	}
	if index, ok := m.indexOfRecord(id); ok {
		t.retireRecord(m, index)
	}
	return nil
}

// clearRecordCopies retires every copy of a decision except keep. A rewrite can
// move copies between slots, so the current mapping is re-read here instead of
// trusting an index captured earlier.
func (t *bucketTable) clearRecordCopies(id uint64, keep int) error {
	m := t.current()
	if m == nil {
		return nil
	}
	for index := 0; index < metaRecordMax; index++ {
		if record, ok := m.readRecord(index); ok && index != keep && record.id == id {
			t.retireRecord(m, index)
		}
	}
	return nil
}

// retireRecord clears one record slot and counts its arena strings as waste, so
// the next rewrite sizes the table by what is still live.
func (t *bucketTable) retireRecord(m *tableMapping, index int) {
	dst := m.recordAt(index)
	binary.LittleEndian.PutUint32(dst[recordOffCRC:], 0)
	var strings uint64
	for _, offset := range [...]int{recordOffPath, recordOffSrcPath, recordOffName, recordOffSrcName} {
		strings += uint64(binary.LittleEndian.Uint32(dst[offset+4:]))
	}
	m.setWaste(m.waste() + strings)
	clear(dst[:recordOffCRC])
	if pending := t.state.pending(t.index); pending > 0 {
		t.state.setPending(t.index, pending-1)
	}
}

func (m *tableMapping) indexOfRecord(id uint64) (int, bool) {
	for index := 0; index < metaRecordMax; index++ {
		if record, ok := m.readRecord(index); ok && record.id == id {
			return index, true
		}
	}
	return 0, false
}

func (t *bucketTable) recordByID(id uint64) (int, bool) {
	m := t.current()
	if m == nil {
		return 0, false
	}
	return m.indexOfRecord(id)
}

// recount rebuilds the pending counter from the records that actually exist. It
// runs during recovery, after any record that could not be retired was kept.
func (t *bucketTable) recount() {
	m := t.current()
	if m == nil {
		t.state.setPending(t.index, 0)
		return
	}
	var live uint16
	for index := 0; index < metaRecordMax; index++ {
		if _, ok := m.readRecord(index); ok {
			live++
		}
	}
	t.state.setPending(t.index, live)
}
