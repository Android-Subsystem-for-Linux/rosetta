//go:build linux || android

package decorfs

import (
	"path/filepath"
	"testing"
)

func TestStateFileSharedAcrossHandles(t *testing.T) {
	path := filepath.Join(t.TempDir(), "state")
	first, err := openStateFile(path)
	if err != nil {
		t.Fatalf("open first: %v", err)
	}
	defer func() { _ = first.close() }()
	second, err := openStateFile(path)
	if err != nil {
		t.Fatalf("open second: %v", err)
	}
	defer func() { _ = second.close() }()

	if second.created(3) {
		t.Fatal("bucket reported as created before it was")
	}
	first.markCreated(3)
	if !second.created(3) {
		t.Fatal("created bit not visible to the other handle")
	}
	if second.created(4) {
		t.Fatal("created bit leaked to a neighbouring bucket")
	}
	first.setDACPending(9, true)
	if !second.anyDACPending() || !second.dacPending(9) || second.dacPending(10) {
		t.Fatal("dacPending bit mismatch")
	}
	first.setDACPending(9, false)
	if second.anyDACPending() {
		t.Fatal("dacPending bit not cleared")
	}
	first.addCap(200, 1)
	if second.capTotal() != 1 || second.bucketCap(200) != 1 {
		t.Fatalf("cap total=%d bucket=%d, want 1/1", second.capTotal(), second.bucketCap(200))
	}
	first.addCap(200, -1)
	if second.capTotal() != 0 || second.bucketCap(200) != 0 {
		t.Fatalf("cap after dec total=%d bucket=%d, want 0/0", second.capTotal(), second.bucketCap(200))
	}
	before := second.generation(9)
	first.bumpGeneration(9)
	if after := second.generation(9); after != before+1 {
		t.Fatalf("generation=%d, want %d", after, before+1)
	}
	epoch := second.attrEpoch(9)
	first.bumpAttr(9)
	if after := second.attrEpoch(9); after != epoch+1 {
		t.Fatalf("attrEpoch=%d, want %d", after, epoch+1)
	}
	first.setLastScrub(1700000000)
	if got := second.lastScrub(); got != 1700000000 {
		t.Fatalf("lastScrub=%d, want 1700000000", got)
	}
	first.enterWrite(9)
	if lease := second.lease(9); lease != 1 {
		t.Fatalf("lease=%d inside the writer, want 1", lease)
	}
	first.leaveWrite(9)
	if lease := second.lease(9); lease != 2 {
		t.Fatalf("lease=%d after the writer, want 2", lease)
	}
}

func TestLeaseSequenceAfterDeadWriter(t *testing.T) {
	path := filepath.Join(t.TempDir(), "state")
	state, err := openStateFile(path)
	if err != nil {
		t.Fatalf("open: %v", err)
	}
	defer func() { _ = state.close() }()
	state.enterWrite(3) // The writer dies without leaving.
	dead := state.lease(3)
	state.enterWrite(3)
	if next := state.lease(3); next&1 == 0 || next == dead {
		t.Fatalf("next writer lease=%d after dead %d, want a different odd value", next, dead)
	}
	state.leaveWrite(3)
	state.enterWrite(3) // Dies again; a later lease holder settles it.
	state.settle(3)
	if settled := state.lease(3); settled&1 != 0 {
		t.Fatalf("settled lease=%d, want even", settled)
	}
}

func (s *stateFile) setCapTotal(total uint32) { s.store32(stateOffCapTotal, total) }

func (s *stateFile) setBucketCap(bucket uint8, value uint16) {
	offset := stateOffBucketCap + int(bucket)/2*4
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

func TestStateBucketCapPackingKeepsNeighbours(t *testing.T) {
	path := filepath.Join(t.TempDir(), "state")
	state, err := openStateFile(path)
	if err != nil {
		t.Fatalf("open: %v", err)
	}
	defer func() { _ = state.close() }()
	state.addCap(4, 1)
	state.addCap(5, 2)
	state.addCap(6, 3)
	if got := state.capTotal(); got != 6 {
		t.Fatalf("capTotal=%d, want 6", got)
	}
	for bucket, want := range map[uint8]uint16{4: 1, 5: 2, 6: 3} {
		if got := state.bucketCap(bucket); got != want {
			t.Fatalf("bucketCap[%d]=%d, want %d", bucket, got, want)
		}
	}
	state.addCap(5, 0xffff)
	if got := state.bucketCap(5); got != 0xffff {
		t.Fatalf("odd bucketCap=%d after saturation, want 65535", got)
	}
	if got := state.bucketCap(4); got != 1 {
		t.Fatalf("odd write disturbed the even neighbour: %d", got)
	}
	if got := state.bucketCap(6); got != 3 {
		t.Fatalf("odd write disturbed the next word: %d", got)
	}
	state.addCap(4, -5)
	if got := state.bucketCap(4); got != 0 {
		t.Fatalf("even bucketCap=%d after underflow clamp, want 0", got)
	}
	if got := state.bucketCap(5); got != 0xffff {
		t.Fatalf("even underflow disturbed the odd neighbour: %d", got)
	}
	if got := state.bucketCap(6); got != 3 {
		t.Fatalf("even underflow disturbed the next word: %d", got)
	}
}
