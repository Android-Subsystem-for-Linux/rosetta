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
	first.bumpSeq(9)
	first.markSynced(9, second.seq(9))
	if synced := second.synced(9); synced != 1 {
		t.Fatalf("synced=%d, want 1", synced)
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
