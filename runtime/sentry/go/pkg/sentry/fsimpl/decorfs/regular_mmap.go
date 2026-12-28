//go:build linux || android

package decorfs

import (
	"io"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
)

// AddMapping implements memmap.Mappable.AddMapping.
func (d *dentry) AddMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) error {
	// Do this unconditionally since whether we have a host FD can change
	// across save/restore.
	d.inode.mmapFile.AddMapping(ar, offset)
	d.inode.mapsMu.Lock()
	defer d.inode.mapsMu.Unlock()
	d.inode.mappings.AddMapping(ms, ar, offset, writable)
	return nil
}

// RemoveMapping implements memmap.Mappable.RemoveMapping.
func (d *dentry) RemoveMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) {
	d.inode.mmapFile.RemoveMapping(ar, offset)
	d.inode.mapsMu.Lock()
	defer d.inode.mapsMu.Unlock()
	d.inode.mappings.RemoveMapping(ms, ar, offset, writable)
}

// CopyMapping implements memmap.Mappable.CopyMapping.
func (d *dentry) CopyMapping(ctx context.Context, ms memmap.MappingSpace, _, dstAR hostarch.AddrRange, offset uint64, writable bool) error {
	return d.AddMapping(ctx, ms, dstAR, offset, writable)
}

// Translate implements memmap.Mappable.Translate.
func (d *dentry) Translate(_ context.Context, required, optional memmap.MappableRange, _ hostarch.AccessType) ([]memmap.Translation, error) {
	d.inode.handleMu.RLock()
	defer d.inode.handleMu.RUnlock()
	fd := d.inode.readFD.RacyLoad()
	if fd < 0 {
		return nil, &memmap.BusError{Err: unix.EBADF}
	}
	var size uint64
	if d.inode.fs.exclusive {
		size = d.inode.size.Load()
	} else {
		var st unix.Stat_t
		if err := unix.Fstat(int(fd), &st); err != nil {
			return nil, &memmap.BusError{Err: err}
		}
		if st.Size > 0 {
			size = uint64(st.Size)
		}
	}
	pgend, ok := hostarch.PageRoundUp(size)
	if !ok || required.Start >= pgend {
		return nil, &memmap.BusError{Err: io.EOF}
	}
	var beyondEOF bool
	if required.End > pgend {
		beyondEOF = true
		required.End = pgend
	}
	if optional.End > pgend {
		optional.End = pgend
	}
	ts := []memmap.Translation{
		{
			Source: optional,
			File:   &d.inode.mmapFile,
			Offset: optional.Start,
			Perms:  hostarch.AnyAccess,
		},
	}
	if beyondEOF {
		return ts, &memmap.BusError{Err: io.EOF}
	}
	return ts, nil
}

// InvalidateUnsavable implements memmap.Mappable.InvalidateUnsavable.
func (d *dentry) InvalidateUnsavable(_ context.Context) error {
	// Host FDs change across save/restore, so invalidate all translations.
	d.inode.mapsMu.Lock()
	defer d.inode.mapsMu.Unlock()
	d.inode.mappings.InvalidateAll(memmap.InvalidateOpts{})
	return nil
}
