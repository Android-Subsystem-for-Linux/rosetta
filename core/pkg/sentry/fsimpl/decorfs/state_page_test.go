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
	first.setPending(200, 5)
	if pending := second.pending(200); pending != 5 {
		t.Fatalf("pending=%d, want 5", pending)
	}
	before := second.generation(9)
	first.bumpGeneration(9)
	if after := second.generation(9); after != before+1 {
		t.Fatalf("generation=%d, want %d", after, before+1)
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

func TestStatePendingPackingKeepsNeighbours(t *testing.T) {
	path := filepath.Join(t.TempDir(), "state")
	state, err := openStateFile(path)
	if err != nil {
		t.Fatalf("open: %v", err)
	}
	defer func() { _ = state.close() }()
	state.setPending(4, 1)
	state.setPending(5, 2)
	state.setPending(6, 3)
	for bucket, want := range map[uint8]uint16{4: 1, 5: 2, 6: 3} {
		if got := state.pending(bucket); got != want {
			t.Fatalf("pending[%d]=%d, want %d", bucket, got, want)
		}
	}
	state.setPending(5, 65535)
	if got := state.pending(4); got != 1 {
		t.Fatalf("odd write disturbed the even neighbour: %d", got)
	}
	if got := state.pending(6); got != 3 {
		t.Fatalf("odd write disturbed the next word: %d", got)
	}
}

func TestStateRejectsForeignFile(t *testing.T) {
	path := filepath.Join(t.TempDir(), "state")
	state, err := openStateFile(path)
	if err != nil {
		t.Fatalf("open: %v", err)
	}
	state.store32(stateOffMagic, 0xdeadbeef)
	_ = state.close()
	if _, err := openStateFile(path); err == nil {
		t.Fatal("foreign magic accepted")
	}
}
