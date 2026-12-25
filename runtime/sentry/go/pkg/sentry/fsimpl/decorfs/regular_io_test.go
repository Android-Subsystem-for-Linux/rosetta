//go:build linux || android

package decorfs

import (
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/safemem"
)

func TestFailedWriteDoesNotGrowObservedSize(t *testing.T) {
	var i inode
	i.init(nil, false /* synthetic */)
	i.size.Store(3)
	rw := dentryReadWriter{d: &dentry{inode: &i}, off: 16}
	i.metadataMu.Lock()
	n, err := rw.WriteFromBlocks(safemem.BlockSeqOf(safemem.BlockFromSafeSlice([]byte("data"))))
	i.metadataMu.Unlock()
	if n != 0 || err != unix.EBADF || i.size.Load() != 3 || rw.off != 16 {
		t.Fatalf("failed write changed file state: n=%d err=%v size=%d offset=%d", n, err, i.size.Load(), rw.off)
	}
}
