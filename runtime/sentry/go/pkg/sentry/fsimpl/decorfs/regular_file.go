//go:build linux || android

package decorfs

import (
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/metric"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/sync"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (i *inode) isRegularFile() bool {
	return i.fileType() == linux.S_IFREG
}

// +stateify savable
type regularFileFD struct {
	fileDescription

	// off is the file offset. off is protected by mu.
	mu  sync.Mutex `state:"nosave"`
	off int64
}

func newRegularFileFD(mnt *vfs.Mount, d *dentry, flags uint32, creds *auth.Credentials) (*regularFileFD, error) {
	fd := &regularFileFD{}
	fd.Init(&d.inode.locks)
	if err := fd.vfsfd.Init(fd, flags, creds, mnt, &d.vfsd, &vfs.FileDescriptionOptions{
		AllowDirectIO: true,
	}); err != nil {
		return nil, err
	}
	if fd.vfsfd.IsWritable() && (d.inode.mode.Load()&0111 != 0) {
		metric.SuspiciousOperationsMetric.Increment(&metric.SuspiciousOperationsTypeOpenedWriteExecuteFile)
	}
	return fd, nil
}

// Release implements vfs.FileDescriptionImpl.Release.
func (*regularFileFD) Release(context.Context) {
}

// Allocate implements vfs.FileDescriptionImpl.Allocate.
func (fd *regularFileFD) Allocate(ctx context.Context, mode, offset, length uint64) error {
	d := fd.dentry()
	return d.doAllocate(ctx, offset, length, func() error {
		return d.inode.allocate(mode, offset, length)
	})
}

// PRead implements vfs.FileDescriptionImpl.PRead.
func (fd *regularFileFD) PRead(ctx context.Context, dst usermem.IOSequence, offset int64, opts vfs.ReadOptions) (int64, error) {
	if offset < 0 {
		return 0, linuxerr.EINVAL
	}
	if opts.Flags&^linux.RWF_HIPRI != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	d := fd.dentry()
	if fd.vfsfd.StatusFlags()&linux.O_DIRECT != 0 {
		if err := d.writeback(ctx, offset, dst.NumBytes()); err != nil {
			return 0, err
		}
	}
	rw := getDentryReadWriter(ctx, d, offset)
	defer putDentryReadWriter(rw)
	return dst.CopyOutFrom(ctx, rw)
}

// Read implements vfs.FileDescriptionImpl.Read.
func (fd *regularFileFD) Read(ctx context.Context, dst usermem.IOSequence, opts vfs.ReadOptions) (int64, error) {
	fd.mu.Lock()
	n, err := fd.PRead(ctx, dst, fd.off, opts)
	fd.off += n
	fd.mu.Unlock()
	return n, err
}

// PWrite implements vfs.FileDescriptionImpl.PWrite.
func (fd *regularFileFD) PWrite(ctx context.Context, src usermem.IOSequence, offset int64, opts vfs.WriteOptions) (int64, error) {
	n, _, err := fd.pwrite(ctx, src, offset, opts)
	return n, err
}

// pwrite returns the number of bytes written, final offset, error. The final
// offset should be ignored by PWrite.
func (fd *regularFileFD) pwrite(ctx context.Context, src usermem.IOSequence, offset int64, opts vfs.WriteOptions) (written, finalOff int64, err error) {
	if offset < 0 {
		return 0, offset, linuxerr.EINVAL
	}
	if opts.Flags&^linux.RWF_HIPRI != 0 {
		return 0, offset, linuxerr.EOPNOTSUPP
	}
	d := fd.dentry()
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	flags := fd.vfsfd.StatusFlags()
	// As in Gofer Shared mode, the inode lock serializes local appenders.
	// External writers can still change EOF between this stat and the write.
	if flags&linux.O_APPEND != 0 {
		if d.inode.needsHostRefresh() {
			if err := d.refreshSizeLocked(ctx); err != nil {
				return 0, offset, err
			}
		}
		offset = int64(d.inode.size.RacyLoad())
	}
	limit, err := vfs.CheckLimit(ctx, offset, src.NumBytes())
	if err != nil {
		return 0, offset, err
	}
	src = src.TakeFirst64(limit)
	if src.NumBytes() > 0 {
		if err := d.inode.host.file.DropCapability(); err != nil {
			return 0, offset, err
		}
	}
	if flags&linux.O_DIRECT != 0 {
		if err := fd.writeCache(ctx, d, offset, src); err != nil {
			return 0, offset, err
		}
	}
	rw := getDentryReadWriter(ctx, d, offset)
	defer putDentryReadWriter(rw)
	n, err := src.CopyInTo(ctx, rw)
	if n > 0 {
		if finishErr := fd.finishWrite(ctx, flags, offset, n); finishErr != nil {
			if err == nil {
				return 0, offset, finishErr
			}
			ctx.Warningf("decorfs: finishWrite after partial write (%d bytes, %v): %v", n, err, finishErr)
		}
	}
	if err != nil {
		return n, offset + n, err
	}
	return n, offset + n, nil
}

// Precondition: fd.dentry().inode.metadataMu is locked.
func (fd *regularFileFD) finishWrite(ctx context.Context, flags uint32, offset, length int64) error {
	if length == 0 {
		return nil
	}
	d := fd.dentry()
	if d.inode.fs.exclusive {
		d.touchCMtimeLocked()
	} else if !d.inode.isSynthetic() {
		// Notify any Exclusive mount aliasing this host inode that size/mtime changed.
		d.inode.host.file.BumpAttr()
	}
	if mode := d.inode.mode.Load(); vfs.ClearSUIDAndSGID(mode) != mode {
		actual, err := d.inode.host.file.ClearModePrivileges()
		if err != nil {
			return err
		}
		d.inode.mode.Store(actual)
	}
	if flags&(linux.O_DSYNC|linux.O_SYNC) != 0 {
		if err := d.writeback(ctx, offset, length); err != nil {
			return err
		}
		if err := d.syncHostFile(ctx, flags&linux.O_SYNC != linux.O_SYNC); err != nil {
			return err
		}
	}
	return nil
}

func (*regularFileFD) writeCache(ctx context.Context, d *dentry, offset int64, src usermem.IOSequence) error {
	// Write dirty cached pages that will be touched by the write back to
	// the host file.
	if err := d.writeback(ctx, offset, src.NumBytes()); err != nil {
		return err
	}

	// Remove touched pages from the cache.
	pgstart := hostarch.PageRoundDown(uint64(offset))
	pgend, ok := hostarch.PageRoundUp(uint64(offset + src.NumBytes()))
	if !ok {
		return linuxerr.EINVAL
	}
	mr := memmap.MappableRange{Start: pgstart, End: pgend}
	var freed []memmap.FileRange

	d.inode.dataMu.Lock()
	d.inode.cache.RemoveRangeWith(mr, func(cseg fsutil.FileRangeIterator) {
		freed = append(freed, memmap.FileRange{Start: cseg.Value(), End: cseg.Value() + cseg.Range().Length()})
	})
	d.inode.dataMu.Unlock()

	// Invalidate mappings of removed pages.
	d.inode.mapsMu.Lock()
	d.inode.mappings.Invalidate(mr, memmap.InvalidateOpts{})
	d.inode.mapsMu.Unlock()

	// Finally free pages removed from the cache.
	mf := d.inode.fs.mf
	for _, freedFR := range freed {
		mf.DecRef(freedFR)
	}
	return nil
}

// Write implements vfs.FileDescriptionImpl.Write.
func (fd *regularFileFD) Write(ctx context.Context, src usermem.IOSequence, opts vfs.WriteOptions) (int64, error) {
	fd.mu.Lock()
	n, off, err := fd.pwrite(ctx, src, fd.off, opts)
	fd.off = off
	fd.mu.Unlock()
	return n, err
}

func (fd *regularFileFD) Seek(ctx context.Context, offset int64, whence int32) (int64, error) {
	fd.mu.Lock()
	defer fd.mu.Unlock()
	newOffset, err := regularFileSeekLocked(ctx, fd.dentry(), fd.off, offset, whence)
	if err != nil {
		return 0, err
	}
	fd.off = newOffset
	return newOffset, nil
}

// Calculate the new offset for a seek operation on a regular file.
func regularFileSeekLocked(ctx context.Context, d *dentry, fdOffset, offset int64, whence int32) (int64, error) {
	switch whence {
	case linux.SEEK_SET:
		// Use offset as specified.
	case linux.SEEK_CUR:
		offset += fdOffset
	case linux.SEEK_END, linux.SEEK_DATA, linux.SEEK_HOLE:
		// Ensure file size is up to date.
		if !d.inode.isSynthetic() {
			if err := d.inode.refreshIfNeeded(ctx); err != nil {
				return 0, err
			}
		}
		size := int64(d.inode.size.Load())
		// For SEEK_DATA and SEEK_HOLE, treat the file as a single contiguous
		// block of data.
		switch whence {
		case linux.SEEK_END:
			offset += size
		case linux.SEEK_DATA:
			if offset >= size {
				return 0, linuxerr.ENXIO
			}
			// Use offset as specified.
		case linux.SEEK_HOLE:
			if offset >= size {
				return 0, linuxerr.ENXIO
			}
			offset = size
		}
	default:
		return 0, linuxerr.EINVAL
	}
	if offset < 0 {
		return 0, linuxerr.EINVAL
	}
	return offset, nil
}

// Sync implements vfs.FileDescriptionImpl.Sync.
func (fd *regularFileFD) Sync(ctx context.Context, opts vfs.SyncOptions) error {
	return fd.dentry().syncCachedFile(ctx, false /* forFilesystemSync */, opts.DataOnly)
}

// ConfigureMMap implements vfs.FileDescriptionImpl.ConfigureMMap.
func (fd *regularFileFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	d := fd.dentry()
	if d.inode.mmapFD.Load() < 0 {
		return linuxerr.ENODEV
	}
	opts.SentryOwnedContent = false
	return vfs.GenericConfigureMMap(&fd.vfsfd, d, opts)
}
