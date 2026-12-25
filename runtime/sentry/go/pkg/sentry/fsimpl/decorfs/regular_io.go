//go:build linux || android

package decorfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/hostfd"
	"gvisor.dev/gvisor/pkg/sync"
)

type dentryReadWriter struct {
	ctx context.Context
	d   *dentry
	off uint64
}

var dentryReadWriterPool = sync.Pool{
	New: func() any { return &dentryReadWriter{} },
}

func getDentryReadWriter(ctx context.Context, d *dentry, offset int64) *dentryReadWriter {
	rw := dentryReadWriterPool.Get().(*dentryReadWriter)
	rw.ctx, rw.d, rw.off = ctx, d, uint64(offset)
	return rw
}

func putDentryReadWriter(rw *dentryReadWriter) {
	rw.ctx, rw.d = nil, nil
	dentryReadWriterPool.Put(rw)
}

// ReadToBlocks implements safemem.Reader.ReadToBlocks.
func (rw *dentryReadWriter) ReadToBlocks(dsts safemem.BlockSeq) (uint64, error) {
	if dsts.IsEmpty() {
		return 0, nil
	}
	rw.d.inode.handleMu.RLock()
	defer rw.d.inode.handleMu.RUnlock()
	fd := rw.d.inode.readFD.RacyLoad()
	if fd < 0 {
		return 0, unix.EBADF
	}
	rw.ctx.UninterruptibleSleepStart()
	n, err := hostfd.Preadv2(fd, dsts, int64(rw.off), 0 /* flags */)
	rw.ctx.UninterruptibleSleepFinish()
	rw.off += n
	return n, err
}

// WriteFromBlocks implements safemem.Writer.WriteFromBlocks.
// The caller holds inode.metadataMu while updating the observed size.
func (rw *dentryReadWriter) WriteFromBlocks(srcs safemem.BlockSeq) (uint64, error) {
	if srcs.IsEmpty() {
		return 0, nil
	}
	rw.d.inode.handleMu.RLock()
	defer rw.d.inode.handleMu.RUnlock()
	fd := rw.d.inode.writeFD.RacyLoad()
	if fd < 0 {
		return 0, unix.EBADF
	}
	rw.ctx.UninterruptibleSleepStart()
	n, err := hostfd.Pwritev2(fd, srcs, int64(rw.off), 0 /* flags */)
	rw.ctx.UninterruptibleSleepFinish()
	rw.off += n
	if n != 0 && rw.off > rw.d.inode.size.RacyLoad() {
		rw.d.inode.size.Store(rw.off)
	}
	return n, err
}
