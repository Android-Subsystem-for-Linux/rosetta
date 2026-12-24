//go:build linux || android

package hostfonts

import (
	"io"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sync"
)

// hostFontBacking owns one read-only host FD shared by concurrent opens and
// mappings of a fontInode. Once all opens release and all mapped page
// references drop, MmapFileRefs calls Close to unmap any sentry internal
// mapping and close the host FD.
type hostFontBacking struct {
	memmap.DefaultMemoryType
	memmap.NoBufferedIOFallback
	fsutil.MmapFileRefs

	fd   int
	size uint64

	mapMu  sync.Mutex
	mapped []byte
}

var (
	_ memmap.Mappable = (*hostFontBacking)(nil)
	_ memmap.File     = (*hostFontBacking)(nil)
)

func newHostFontBacking(fd int, size uint64) *hostFontBacking {
	b := &hostFontBacking{
		fd:   fd,
		size: size,
	}
	b.Closer = b
	return b
}

// Close implements io.Closer for fsutil.MmapFileRefs.
func (b *hostFontBacking) Close() error {
	b.mapMu.Lock()
	mapped := b.mapped
	b.mapped = nil
	b.mapMu.Unlock()
	if mapped != nil {
		_ = unix.Munmap(mapped)
	}
	if b.fd >= 0 {
		fd := b.fd
		b.fd = -1
		return unix.Close(fd)
	}
	return nil
}

// AddMapping implements memmap.Mappable.AddMapping.
func (*hostFontBacking) AddMapping(_ context.Context, _ memmap.MappingSpace, _ hostarch.AddrRange, _ uint64, writable bool) error {
	if writable {
		return linuxerr.EROFS
	}
	return nil
}

// RemoveMapping implements memmap.Mappable.RemoveMapping.
func (*hostFontBacking) RemoveMapping(context.Context, memmap.MappingSpace, hostarch.AddrRange, uint64, bool) {
}

// CopyMapping implements memmap.Mappable.CopyMapping.
func (b *hostFontBacking) CopyMapping(ctx context.Context, ms memmap.MappingSpace, _, dstAR hostarch.AddrRange, offset uint64, writable bool) error {
	return b.AddMapping(ctx, ms, dstAR, offset, writable)
}

// Translate implements memmap.Mappable.Translate.
func (b *hostFontBacking) Translate(_ context.Context, required, optional memmap.MappableRange, at hostarch.AccessType) ([]memmap.Translation, error) {
	if at.Write {
		return nil, &memmap.BusError{Err: linuxerr.EROFS}
	}
	if b.size == 0 {
		return nil, &memmap.BusError{Err: io.EOF}
	}
	pgend, ok := hostarch.PageRoundUp(b.size)
	if !ok {
		return nil, &memmap.BusError{Err: io.EOF}
	}
	if required.Start >= pgend {
		return nil, &memmap.BusError{Err: io.EOF}
	}
	var err error
	if required.End > pgend {
		required.End = pgend
		err = &memmap.BusError{Err: io.EOF}
	}
	if optional.End > pgend {
		optional.End = pgend
	}
	return []memmap.Translation{{
		Source: optional,
		File:   b,
		Offset: optional.Start,
		Perms:  hostarch.Read,
	}}, err
}

// MayUseHugepages implements memmap.Mappable.MayUseHugepages.
func (*hostFontBacking) MayUseHugepages() bool { return false }

// InvalidateUnsavable implements memmap.Mappable.InvalidateUnsavable.
func (*hostFontBacking) InvalidateUnsavable(context.Context) error { return nil }

// DataFD implements memmap.File.DataFD.
func (b *hostFontBacking) DataFD(memmap.FileRange) (int, error) {
	return b.fd, nil
}

// FD implements memmap.File.FD.
func (b *hostFontBacking) FD() int {
	return b.fd
}

// MapInternal implements memmap.File.MapInternal.
func (b *hostFontBacking) MapInternal(fr memmap.FileRange, at hostarch.AccessType) (safemem.BlockSeq, error) {
	if at.Write {
		return safemem.BlockSeq{}, &memmap.BusError{Err: linuxerr.EROFS}
	}
	if b.size == 0 {
		return safemem.BlockSeq{}, &memmap.BusError{Err: io.EOF}
	}
	pgend, ok := hostarch.PageRoundUp(b.size)
	if !ok || fr.End > pgend {
		return safemem.BlockSeq{}, &memmap.BusError{Err: io.EOF}
	}
	b.mapMu.Lock()
	defer b.mapMu.Unlock()
	if b.mapped == nil {
		data, err := unix.Mmap(b.fd, 0, int(pgend), unix.PROT_READ, unix.MAP_PRIVATE)
		if err != nil {
			return safemem.BlockSeq{}, &memmap.BusError{Err: err}
		}
		b.mapped = data
	}
	if fr.End > uint64(len(b.mapped)) {
		return safemem.BlockSeq{}, &memmap.BusError{Err: io.EOF}
	}
	return safemem.BlockSeqOf(safemem.BlockFromUnsafeSlice(b.mapped[fr.Start:fr.End])), nil
}
