//go:build linux || android

package decorfs

import (
	"bytes"
	"encoding/binary"
	"hash/crc32"
	"os"
	"path/filepath"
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
	table, _ := newTestTable(t, 7)
	id := testID(11)
	if _, found, err := table.slot(id); err != nil || found {
		t.Fatalf("empty slot: found=%v err=%v", found, err)
	}
	if _, _, err := table.put(id, metaSlot{uid: 1000, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put: %v", err)
	}
	slot, found, err := table.slot(id)
	if err != nil || !found || slot.uid != 1000 || !slot.has(metaFlagUID) {
		t.Fatalf("slot after put: %+v found=%v err=%v", slot, found, err)
	}
	if _, _, err := table.put(id, metaSlot{gid: 2000, flags: metaFlagGID}, nil, false); err != nil {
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
	if _, _, err := table.put(id, metaSlot{uid: 7, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put: %v", err)
	}
	if _, _, err := table.put(id, metaSlot{}, nil, true); err != nil {
		t.Fatalf("remove: %v", err)
	}
	if _, found, err := table.slot(id); err != nil || found {
		t.Fatalf("slot after remove: found=%v err=%v", found, err)
	}
	if used := table.current().used(); used != 0 {
		t.Fatalf("used=%d, want 0", used)
	}
	// The tombstone must be reusable: a later insert may take its place.
	if _, _, err := table.put(id, metaSlot{gid: 9, flags: metaFlagGID}, nil, false); err != nil {
		t.Fatalf("reinsert: %v", err)
	}
	slot, found, err := table.slot(id)
	if err != nil || !found || slot.gid != 9 {
		t.Fatalf("reinserted slot: %+v found=%v err=%v", slot, found, err)
	}
}

func TestTableGrowAndCompact(t *testing.T) {
	table, state := newTestTable(t, 7)
	peer := newBucketTable(table.dir, table.index, state)
	t.Cleanup(func() { _ = peer.close() })
	generation := state.generation(7)
	put := func(writer *bucketTable, value uint64) {
		t.Helper()
		id := testID(value)
		if _, _, err := writer.put(id, metaSlot{uid: uint32(value), gid: uint32(value * 2), flags: metaFlagUID | metaFlagGID}, nil, false); err != nil {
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
	// Delete most slots and compact back down to metaMinSlots.
	for value := uint64(5); value <= 200; value++ {
		if _, _, err := table.put(testID(value), metaSlot{}, nil, true); err != nil {
			t.Fatalf("remove %d: %v", value, err)
		}
	}
	if err := table.compact(); err != nil {
		t.Fatalf("compact: %v", err)
	}
	if got := table.current().capacity; got != metaMinSlots {
		t.Fatalf("capacity after compact=%d, want %d", got, metaMinSlots)
	}
	if got := table.current().tombs(); got != 0 {
		t.Fatalf("header tombs after compact=%d, want 0", got)
	}
	if got := countTombstones(table.current()); got != 0 {
		t.Fatalf("scanned tombstones after compact=%d, want 0", got)
	}
	if err := peer.attach(); err != nil {
		t.Fatalf("peer attach after compact: %v", err)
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
	if _, _, err := table.put(id, metaSlot{uid: 4242, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put: %v", err)
	}
	mapping := table.current()
	index, _, _, exists := mapping.probe(id)
	if !exists {
		t.Fatal("slot not found")
	}
	at := mapping.slotIndex(index)
	_, firstGen, firstOK := readSlotCopy(at[:copySize])
	_, secondGen, secondOK := readSlotCopy(at[copySize:])
	target := at[:copySize]
	authoritative := firstGen
	if secondOK && (!firstOK || int32(secondGen-firstGen) > 0) {
		target, authoritative = at[copySize:], secondGen
	}
	other := at[:copySize]
	if len(target) == len(at[:copySize]) && &target[0] == &at[0] {
		other = at[copySize:]
	}
	binary.LittleEndian.PutUint32(other[copyOffGen:], nextSlotGen(authoritative)-1)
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
	if _, _, err := table.put(id, metaSlot{}, value, false); err != nil {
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
	if _, _, err := table.put(id, slot, large, false); err != nil {
		t.Fatalf("replace blob: %v", err)
	}
	slot, found, err = table.slot(id)
	if err != nil || !found {
		t.Fatalf("slot after replace: found=%v err=%v", found, err)
	}
	if got := table.current().blob(slot.blobOff, slot.blobLen); string(got) != string(large) {
		t.Fatal("replaced blob content changed")
	}
	if _, _, err := table.put(id, slot, []byte{}, false); err != nil {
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
		if _, _, err := table.put(testID(value), metaSlot{uid: uint32(value), flags: metaFlagUID}, blob, false); err != nil {
			t.Fatalf("put %d: %v", value, err)
		}
	}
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

func TestSlotChecksumRejectsCorruption(t *testing.T) {
	table, _ := newTestTable(t, 7)
	id := testID(15)
	if _, _, err := table.put(id, metaSlot{uid: 55, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put: %v", err)
	}
	mapping := table.current()
	index, _, _, _ := mapping.probe(id)
	at := mapping.slotIndex(index)
	_, firstGen, firstOK := readSlotCopy(at[:copySize])
	_, secondGen, secondOK := readSlotCopy(at[copySize:])
	target := at[:copySize]
	if secondOK && (!firstOK || int32(secondGen-firstGen) > 0) {
		target = at[copySize:]
	}
	target[copyOffUID] ^= 0xff
	if slot, state := mapping.readSlot(index); state == slotLive && slot.uid == 55^0xff {
		t.Fatal("corrupted slot was accepted as live")
	}
}

func readSlotCopy(src []byte) (metaSlot, uint32, bool) {
	gen := loadSlotGen(src)
	if gen == 0 || gen&1 != 0 {
		return metaSlot{}, 0, false
	}
	slot, ok := verifySlotCopy(src)
	if !ok {
		return metaSlot{}, 0, false
	}
	return slot, gen, true
}

func countTombstones(m *tableMapping) uint64 {
	var count uint64
	for i := range m.capacity {
		if _, state := m.readSlot(i); state == slotTomb {
			count++
		}
	}
	return count
}

func TestTableTombstoneChurnReclaimsWithoutGrowth(t *testing.T) {
	table, _ := newTestTable(t, 7)
	// Seed 16 live slots (well below half of metaMinSlots=64).
	for i := uint64(1); i <= 16; i++ {
		blob := []byte{byte(i), byte(i >> 8)}
		if _, _, err := table.put(testID(i), metaSlot{uid: uint32(i), flags: metaFlagUID}, blob, false); err != nil {
			t.Fatalf("seed put %d: %v", i, err)
		}
	}
	// Churn 500 distinct ephemeral IDs through put+remove. Tombstone compaction
	// must keep occupied slots <= 3/4 capacity without growing past metaMinSlots.
	for i := uint64(1000); i < 1500; i++ {
		id := testID(i)
		if _, _, err := table.put(id, metaSlot{uid: 99, flags: metaFlagUID}, nil, false); err != nil {
			t.Fatalf("churn put %d: %v", i, err)
		}
		if _, _, err := table.put(id, metaSlot{}, nil, true); err != nil {
			t.Fatalf("churn remove %d: %v", i, err)
		}
		m := table.current()
		if m.capacity != metaMinSlots {
			t.Fatalf("churn %d grew capacity to %d, want %d", i, m.capacity, metaMinSlots)
		}
		if m.used()+m.tombs() > m.capacity*3/4 {
			t.Fatalf("churn %d exceeded 3/4 load: used=%d tombs=%d cap=%d", i, m.used(), m.tombs(), m.capacity)
		}
	}
	m := table.current()
	if got, want := m.tombs(), countTombstones(m); got != want {
		t.Fatalf("header tombs=%d, scanned=%d", got, want)
	}
	for i := uint64(1); i <= 16; i++ {
		slot, found, err := table.slot(testID(i))
		if err != nil || !found || slot.uid != uint32(i) {
			t.Fatalf("live slot %d corrupted after churn: %+v found=%v err=%v", i, slot, found, err)
		}
		blob := m.blob(slot.blobOff, slot.blobLen)
		if len(blob) != 2 || blob[0] != byte(i) {
			t.Fatalf("live blob %d corrupted after churn: %v", i, blob)
		}
	}
}

func TestSlotCorruptNewerCopyFallsBackAndRecoversOnStore(t *testing.T) {
	table, _ := newTestTable(t, 7)
	id := testID(99)
	if _, _, err := table.put(id, metaSlot{uid: 100, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put 1: %v", err)
	}
	if _, _, err := table.put(id, metaSlot{uid: 200, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put 2: %v", err)
	}
	m := table.current()
	index, _, _, exists := m.probe(id)
	if !exists {
		t.Fatal("slot not found")
	}
	at := m.slotIndex(index)
	// Corrupt the newer copy (copy 1, uid=200); readSlot must fall back to copy 0 (uid=100).
	at[copySize+copyOffUID] ^= 0xff
	slot, found, err := table.slot(id)
	if err != nil || !found || slot.uid != 100 {
		t.Fatalf("fallback readSlot = %+v found=%v err=%v, want uid=100", slot, found, err)
	}
	// A subsequent storeSlot must overwrite the corrupt copy and preserve copy 0 during the write.
	if _, _, err := table.put(id, metaSlot{uid: 300, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("put 3: %v", err)
	}
	slot, found, err = table.slot(id)
	if err != nil || !found || slot.uid != 300 {
		t.Fatalf("recovered slot = %+v found=%v err=%v, want uid=300", slot, found, err)
	}
}

func TestSlotLayoutAndFull32BitCRC32C(t *testing.T) {
	if copySize != 64 || metaSlotSize != 128 {
		t.Fatalf("slot geometry = %d/%d, want 64/128", copySize, metaSlotSize)
	}
	if copyOffGen != 0 || copyOffCRC != 4 || copyOffDev != 8 || copyOffIno != 16 || copyOffReserved != 38 {
		t.Fatalf("unexpected offsets: gen=%d crc=%d dev=%d ino=%d reserved=%d",
			copyOffGen, copyOffCRC, copyOffDev, copyOffIno, copyOffReserved)
	}

	var buf [copySize]byte
	// Pre-fill reserved bytes with non-zero garbage to verify encodeSlotBody clears them.
	buf[copyOffReserved] = 0xaa
	buf[copyOffReserved+1] = 0x55
	want := metaSlot{
		dev:     0x1122334455667788,
		ino:     0x8877665544332211,
		uid:     1000,
		gid:     2000,
		links:   3,
		flags:   metaFlagUID | metaFlagGID | metaFlagXattr,
		blobOff: 8192,
		blobLen: 128,
		object:  [16]byte{1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16},
	}
	encodeSlotBody(buf[:], want)
	if buf[copyOffReserved] != 0 || buf[copyOffReserved+1] != 0 {
		t.Fatalf("reserved bytes not zeroed: %x %x", buf[copyOffReserved], buf[copyOffReserved+1])
	}
	wantCRC := crc32.Checksum(buf[copyOffDev:copySize], tableCRC)
	if gotCRC := binary.LittleEndian.Uint32(buf[copyOffCRC:]); gotCRC != wantCRC {
		t.Fatalf("stored CRC32C = %#x, want %#x", gotCRC, wantCRC)
	}
	got, ok := verifySlotCopy(buf[:])
	if !ok || got != want {
		t.Fatalf("verifySlotCopy = %+v ok=%v, want %+v", got, ok, want)
	}

	// Flipping any byte in the 32-bit CRC (including upper 16 bits at +2/+3) or
	// anywhere in the contiguous payload [8..64) must fail verification.
	for off := copyOffCRC; off < copySize; off++ {
		corrupt := buf
		corrupt[off] ^= 0x01
		if _, ok := verifySlotCopy(corrupt[:]); ok {
			t.Fatalf("verifySlotCopy accepted 1-bit flip at offset %d", off)
		}
	}
}

func TestSlotGenUint32WraparoundAndABA(t *testing.T) {
	table, _ := newTestTable(t, 7)
	id := testID(77)
	if _, _, err := table.put(id, metaSlot{uid: 1, flags: metaFlagUID}, nil, false); err != nil {
		t.Fatalf("initial put: %v", err)
	}
	m := table.current()
	index, slot, _, exists := m.probe(id)
	if !exists {
		t.Fatal("slot not found")
	}
	at := m.slotIndex(index)

	seedCopies := func(g0, g1 uint32, uid0, uid1 uint32) {
		clear(at)
		s0 := slot
		s0.uid = uid0
		s1 := slot
		s1.uid = uid1
		encodeSlotBody(at[:copySize], s0)
		storeSlotGen(at[:copySize], g0)
		encodeSlotBody(at[copySize:], s1)
		storeSlotGen(at[copySize:], g1)
	}

	// Crossing the signed int32 boundary (0x7ffffffe -> 0x80000000).
	seedCopies(0x7ffffffe, 0x7ffffffc, 10, 9)
	slot.uid = 11
	m.storeSlot(index, slot)
	got, gen, second, ok := selectSlotCopy(at)
	if !ok || !second || gen != 0x80000000 || got.uid != 11 {
		t.Fatalf("signed boundary store: uid=%d gen=%#x second=%v ok=%v", got.uid, gen, second, ok)
	}

	// Crossing 2^32 wraparound: 0xfffffffe -> skip 0 -> 2 -> 4.
	seedCopies(0xfffffffe, 0xfffffffc, 20, 19)
	slot.uid = 21
	m.storeSlot(index, slot)
	got, gen, second, ok = selectSlotCopy(at)
	if !ok || !second || gen != 2 || got.uid != 21 {
		t.Fatalf("wraparound store (copy 1): uid=%d gen=%#x second=%v ok=%v, want uid=21 gen=2", got.uid, gen, second, ok)
	}
	if loadSlotGen(at[:copySize]) != 0xfffffffe || loadSlotGen(at[copySize:]) != 2 {
		t.Fatalf("unexpected gens after wrap: g0=%#x g1=%#x", loadSlotGen(at[:copySize]), loadSlotGen(at[copySize:]))
	}

	// Next write advances cleanly to gen=4 on copy 0.
	slot.uid = 22
	m.storeSlot(index, slot)
	got, gen, second, ok = selectSlotCopy(at)
	if !ok || second || gen != 4 || got.uid != 22 {
		t.Fatalf("post-wrap store (copy 0): uid=%d gen=%#x second=%v ok=%v, want uid=22 gen=4", got.uid, gen, second, ok)
	}

	// Symmetric orientation: copy 0 wrapped to 2, copy 1 still at 0xfffffffe.
	seedCopies(2, 0xfffffffe, 31, 30)
	got, gen, second, ok = selectSlotCopy(at)
	if !ok || second || gen != 2 || got.uid != 31 {
		t.Fatalf("symmetric wrap select: uid=%d gen=%#x second=%v ok=%v, want uid=31 gen=2 copy0", got.uid, gen, second, ok)
	}

	// Corrupting the wrapped copy (gen=2) falls back to 0xfffffffe, and the
	// next storeSlot overwrites the corrupted copy with gen=2 again.
	at[copyOffCRC+3] ^= 0x80
	got, gen, second, ok = selectSlotCopy(at)
	if !ok || !second || gen != 0xfffffffe || got.uid != 30 {
		t.Fatalf("corrupt wrapped fallback: uid=%d gen=%#x second=%v ok=%v, want uid=30 gen=0xfffffffe", got.uid, gen, second, ok)
	}
	slot.uid = 32
	m.storeSlot(index, slot)
	got, gen, second, ok = selectSlotCopy(at)
	if !ok || second || gen != 2 || got.uid != 32 {
		t.Fatalf("recovery after corrupt wrap: uid=%d gen=%#x second=%v ok=%v, want uid=32 gen=2", got.uid, gen, second, ok)
	}
}
