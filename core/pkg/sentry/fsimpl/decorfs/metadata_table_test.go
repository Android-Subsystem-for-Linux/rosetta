//go:build linux || android

package decorfs

import (
	"bytes"
	"encoding/binary"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func newTestTable(t *testing.T, index uint8) (*bucketTable, *stateFile) {
	t.Helper()
	dir := t.TempDir()
	state, err := openStateFile(filepath.Join(dir, "state"))
	if err != nil {
		t.Fatalf("open state: %v", err)
	}
	bucket := filepath.Join(dir, "bucket")
	if err := os.MkdirAll(bucket, 0o700); err != nil {
		t.Fatalf("mkdir bucket: %v", err)
	}
	table := newBucketTable(bucket, index, state)
	t.Cleanup(func() {
		_ = table.close()
		_ = state.close()
	})
	return table, state
}

func testID(value uint64) fileID { return fileID{dev: 300, ino: value} }

func TestTablePutAndSlot(t *testing.T) {
	table, state := newTestTable(t, 7)
	id := testID(11)
	if _, found, err := table.slot(id); err != nil || found {
		t.Fatalf("empty slot: found=%v err=%v", found, err)
	}
	if err := table.put(id, metaSlot{uid: 1000, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put: %v", err)
	}
	slot, found, err := table.slot(id)
	if err != nil || !found || slot.uid != 1000 || !slot.has(metaFlagUID) {
		t.Fatalf("slot after put: %+v found=%v err=%v", slot, found, err)
	}
	if state.seq(7) == 0 {
		t.Fatal("slot write did not advance the bucket sequence")
	}
	if err := table.put(id, metaSlot{gid: 2000, flags: metaFlagGID}, nil, false); err != nil {
		t.Fatalf("second put: %v", err)
	}
	slot, found, err = table.slot(id)
	if err != nil || !found || slot.gid != 2000 {
		t.Fatalf("slot after second put: %+v found=%v err=%v", slot, found, err)
	}
	if used := table.current().used(); used != 1 {
		t.Fatalf("used=%d, want 1", used)
	}
}

func TestTableRemoveTombstone(t *testing.T) {
	table, _ := newTestTable(t, 7)
	id := testID(12)
	if err := table.put(id, metaSlot{uid: 7, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put: %v", err)
	}
	if err := table.put(id, metaSlot{}, nil, true); err != nil {
		t.Fatalf("remove: %v", err)
	}
	if _, found, err := table.slot(id); err != nil || found {
		t.Fatalf("slot after remove: found=%v err=%v", found, err)
	}
	if used := table.current().used(); used != 0 {
		t.Fatalf("used=%d, want 0", used)
	}
	// The tombstone must be reusable: a later insert may take its place.
	if err := table.put(id, metaSlot{gid: 9, flags: metaFlagGID}, nil, false); err != nil {
		t.Fatalf("reinsert: %v", err)
	}
	slot, found, err := table.slot(id)
	if err != nil || !found || slot.gid != 9 {
		t.Fatalf("reinserted slot: %+v found=%v err=%v", slot, found, err)
	}
}

func TestTableGrowKeepsValues(t *testing.T) {
	table, state := newTestTable(t, 7)
	peer := newBucketTable(table.dir, table.index, state)
	t.Cleanup(func() { _ = peer.close() })
	generation := state.generation(7)
	put := func(writer *bucketTable, value uint64) {
		t.Helper()
		id := testID(value)
		if err := writer.put(id, metaSlot{uid: uint32(value), gid: uint32(value * 2), flags: metaFlagUID | metaFlagGID}, nil, false); err != nil {
			t.Fatalf("put %d: %v", value, err)
		}
	}
	put(peer, 1)
	for value := uint64(2); value < 200; value++ {
		put(table, value)
	}
	put(peer, 200)
	mapping := table.current()
	if mapping.capacity < 128 {
		t.Fatalf("capacity=%d, want growth past 64", mapping.capacity)
	}
	if state.generation(7) == generation {
		t.Fatal("growth did not advance the bucket generation")
	}
	for value := uint64(1); value <= 200; value++ {
		slot, found, err := table.slot(testID(value))
		if err != nil || !found {
			t.Fatalf("slot %d lost: found=%v err=%v", value, found, err)
		}
		if slot.uid != uint32(value) || slot.gid != uint32(value*2) {
			t.Fatalf("slot %d changed: %+v", value, slot)
		}
	}
	maps, err := os.ReadFile("/proc/self/maps")
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(maps, []byte(table.path+" (deleted)")) {
		t.Fatal("replaced tables remain mapped after both instances accessed the current table")
	}
}

// TestTableTornWriteKeepsOldValue simulates a writer that dies after starting a
// slot update: the copy it was writing is invalid, the other must still answer.
func TestTableTornWriteKeepsOldValue(t *testing.T) {
	table, _ := newTestTable(t, 7)
	id := testID(13)
	if err := table.put(id, metaSlot{uid: 4242, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put: %v", err)
	}
	mapping := table.current()
	index, exists := mapping.probe(id)
	if !exists {
		t.Fatal("slot not found")
	}
	at := mapping.slotIndex(index)
	_, firstGen, firstOK := readSlotCopy(at[:copySize])
	_, secondGen, secondOK := readSlotCopy(at[copySize:])
	target := at[:copySize]
	authoritative := firstGen
	if secondOK && (!firstOK || secondGen > firstGen) {
		target, authoritative = at[copySize:], secondGen
	}
	other := at[:copySize]
	if len(target) == len(at[:copySize]) && &target[0] == &at[0] {
		other = at[copySize:]
	}
	// Odd generation plus a half-written payload is what a killed writer leaves.
	binary.LittleEndian.PutUint64(other[copyOffGen:], authoritative+1)
	binary.LittleEndian.PutUint64(other[copyOffDev:], 0xdead)
	slot, found, err := table.slot(id)
	if err != nil || !found {
		t.Fatalf("slot after torn write: found=%v err=%v", found, err)
	}
	if slot.uid != 4242 {
		t.Fatalf("torn write lost the committed value: %+v", slot)
	}
}

func TestTableBlobRoundTrip(t *testing.T) {
	table, _ := newTestTable(t, 7)
	id := testID(14)
	value := make([]byte, 4096)
	for i := range value {
		value[i] = byte(i)
	}
	if err := table.put(id, metaSlot{}, value, false); err != nil {
		t.Fatalf("put blob: %v", err)
	}
	slot, found, err := table.slot(id)
	if err != nil || !found || slot.blobLen != uint32(len(value)) {
		t.Fatalf("slot blob: %+v found=%v err=%v", slot, found, err)
	}
	if got := table.current().blob(slot.blobOff, slot.blobLen); string(got) != string(value) {
		t.Fatal("blob content changed")
	}
	large := make([]byte, 64<<10)
	for i := range large {
		large[i] = byte(i * 7)
	}
	if err := table.put(id, slot, large, false); err != nil {
		t.Fatalf("replace blob: %v", err)
	}
	slot, found, err = table.slot(id)
	if err != nil || !found {
		t.Fatalf("slot after replace: found=%v err=%v", found, err)
	}
	if got := table.current().blob(slot.blobOff, slot.blobLen); string(got) != string(large) {
		t.Fatal("replaced blob content changed")
	}
	if err := table.put(id, slot, []byte{}, false); err != nil {
		t.Fatalf("drop blob: %v", err)
	}
	slot, _, err = table.slot(id)
	if err != nil {
		t.Fatalf("slot after drop: %v", err)
	}
	if slot.blobLen != 0 {
		t.Fatalf("blob not dropped: len=%d", slot.blobLen)
	}
}

func TestTableRewriteKeepsSlotsAndBlobs(t *testing.T) {
	table, _ := newTestTable(t, 7)
	for value := uint64(1); value <= 40; value++ {
		blob := []byte{byte(value), byte(value >> 8)}
		if err := table.put(testID(value), metaSlot{uid: uint32(value), flags: metaFlagUID}, blob, false); err != nil {
			t.Fatalf("put %d: %v", value, err)
		}
	}
	// Force a rewrite at the same capacity, which also compacts the arena.
	if err := table.rewrite(table.current().capacity, tableSize(table.current().capacity, 128<<10)); err != nil {
		t.Fatalf("rewrite: %v", err)
	}
	for value := uint64(1); value <= 40; value++ {
		slot, found, err := table.slot(testID(value))
		if err != nil || !found {
			t.Fatalf("slot %d: found=%v err=%v", value, found, err)
		}
		if slot.uid != uint32(value) {
			t.Fatalf("slot %d changed: %+v", value, slot)
		}
		blob := table.current().blob(slot.blobOff, slot.blobLen)
		if len(blob) != 2 || blob[0] != byte(value) {
			t.Fatalf("blob %d changed: %v", value, blob)
		}
	}
}

func TestTableRecordExhaustion(t *testing.T) {
	table, _ := newTestTable(t, 7)
	for index := 0; index < metaRecordMax; index++ {
		if _, err := table.allocRecord(testRecord(uint64(index + 1))); err != nil {
			t.Fatalf("alloc %d: %v", index, err)
		}
	}
	if _, err := table.allocRecord(testRecord(99)); err == nil {
		t.Fatal("ninth record was accepted")
	}
}

func testRecord(id uint64) decisionRecord {
	return decisionRecord{
		kind:       operationRemove,
		count:      3,
		id:         id,
		parent:     testID(1000 + id),
		original:   testID(2000 + id),
		path:       "/data/data/example/files/deep/path",
		name:       "name",
		sourceName: "source",
	}
}

func TestRecordRoundTrip(t *testing.T) {
	table, _ := newTestTable(t, 7)
	record := testRecord(7)
	index, err := table.allocRecord(record)
	if err != nil {
		t.Fatalf("alloc: %v", err)
	}
	stored, ok := table.record(index)
	if !ok {
		t.Fatal("record missing")
	}
	if stored != record {
		t.Fatalf("round trip mismatch:\n got %+v\nwant %+v", stored, record)
	}
	if found, ok := table.recordByID(record.id); !ok || found != index {
		t.Fatalf("recordByID=%d,%v want %d", found, ok, index)
	}
}

// TestRecordTornClearLeavesInvalid mimics a crash after the checksum was cleared:
// the body may still hold the old bytes, but the record must read as absent.
func TestRecordTornClearLeavesInvalid(t *testing.T) {
	table, _ := newTestTable(t, 7)
	index, err := table.allocRecord(testRecord(8))
	if err != nil {
		t.Fatalf("alloc: %v", err)
	}
	mapping := table.current()
	binary.LittleEndian.PutUint32(mapping.recordAt(index)[recordOffCRC:], 0)
	if _, ok := table.record(index); ok {
		t.Fatal("record with a cleared checksum was accepted")
	}
	table.recount()
	if pending := table.state.pending(7); pending != 0 {
		t.Fatalf("pending=%d, want 0", pending)
	}
}

func TestRetiredRecordsDoNotGrowTable(t *testing.T) {
	table, _ := newTestTable(t, 7)
	record := testRecord(1)
	record.path = "/" + strings.Repeat("p", 4095)
	// Each cycle fills the headroom with retired locators, forcing rewrites.
	for id := range uint64(4 * arenaHeadroom / len(record.path)) {
		record.id = id + 1
		if _, err := table.allocRecord(record); err != nil {
			t.Fatal(err)
		}
		if err := table.clearRecordByID(record.id); err != nil {
			t.Fatal(err)
		}
	}
	if size, limit := int64(len(table.current().data)), tableSize(metaMinSlots, 2*arenaHeadroom); size > limit {
		t.Fatalf("table grew to %d bytes holding no live record, limit %d", size, limit)
	}
}

func TestRecordRewritePreservesPayload(t *testing.T) {
	table, _ := newTestTable(t, 7)
	record := testRecord(9)
	record.path = "/data/data/a-much-longer-locator/with/several/segments"
	record.sourcePath = "/data/data/another/locator"
	if _, err := table.allocRecord(record); err != nil {
		t.Fatalf("alloc: %v", err)
	}
	if err := table.rewrite(table.current().capacity, tableSize(table.current().capacity, 128<<10)); err != nil {
		t.Fatalf("rewrite: %v", err)
	}
	records := table.current().records()
	if len(records) != 1 || records[0] != record {
		t.Fatalf("records after rewrite: %+v, want %+v", records, record)
	}
}

func TestSlotChecksumRejectsCorruption(t *testing.T) {
	table, _ := newTestTable(t, 7)
	id := testID(15)
	if err := table.put(id, metaSlot{uid: 55, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put: %v", err)
	}
	mapping := table.current()
	index, _ := mapping.probe(id)
	at := mapping.slotIndex(index)
	_, firstGen, firstOK := readSlotCopy(at[:copySize])
	_, secondGen, secondOK := readSlotCopy(at[copySize:])
	target := at[:copySize]
	if secondOK && (!firstOK || secondGen > firstGen) {
		target = at[copySize:]
	}
	// Flip a payload byte in the authoritative copy: it must read as unusable.
	target[copyOffUID] ^= 0xff
	if slot, state := mapping.readSlot(index); state == slotLive && slot.uid == 55^0xff {
		t.Fatal("corrupted slot was accepted as live")
	}
}
