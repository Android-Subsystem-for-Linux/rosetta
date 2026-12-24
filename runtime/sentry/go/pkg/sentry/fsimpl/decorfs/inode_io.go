//go:build linux || android

package decorfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
)

func (d *dentry) doAllocate(_ context.Context, offset, length uint64, allocate func() error) error {
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()

	// Allocating a smaller size is a noop.
	size := offset + length
	if d.inode.isSynthetic() && size <= d.inode.size.RacyLoad() {
		return nil
	}

	err := allocate()
	if err != nil {
		return err
	}
	if size > d.inode.size.RacyLoad() {
		d.inode.updateSizeLocked(size)
	}
	if d.inode.isSynthetic() || d.inode.fs.exclusive {
		d.touchCMtimeLocked()
	} else {
		d.inode.host.file.BumpAttr()
	}
	return nil
}

// Preconditions: d.inode.metadataMu must be locked.
func (i *inode) updateSizeLocked(newSize uint64) {
	i.dataMu.Lock()
	i.updateSizeAndUnlockDataMuLocked(newSize)
}

// Preconditions: i.metadataMu and i.dataMu must be locked.
//
// Postconditions: i.dataMu is unlocked.
// +checklocksrelease:i.dataMu
func (i *inode) updateSizeAndUnlockDataMuLocked(newSize uint64) {
	oldSize := i.size.RacyLoad()
	i.size.Store(newSize)
	// i.dataMu must be unlocked to lock i.mapsMu and invalidate mappings
	// below. This allows concurrent calls to Read/Translate/etc. These
	// functions synchronize with truncation by refusing to use cache
	// contents beyond the new i.size. (We are still holding i.metadataMu,
	// so we can't race with Write or another truncate.)
	i.dataMu.Unlock()
	if newSize < oldSize {
		oldpgend, _ := hostarch.PageRoundUp(oldSize)
		newpgend, _ := hostarch.PageRoundUp(newSize)
		if oldpgend != newpgend {
			i.mapsMu.Lock()
			i.mappings.Invalidate(memmap.MappableRange{Start: newpgend, End: oldpgend}, memmap.InvalidateOpts{
				// Compare Linux's mm/truncate.c:truncate_setsize() =>
				// truncate_pagecache() =>
				// mm/memory.c:unmap_mapping_range(evencows=1).
				InvalidatePrivate: true,
			})
			i.mapsMu.Unlock()
		}
		// We are now guaranteed that there are no translations of
		// truncated pages, and can remove them from the cache. Since
		// truncated pages have been removed from the host file, they
		// should be dropped without being written back.
		i.dataMu.Lock()
		i.cache.Truncate(newSize, i.fs.mf)
		i.dirty.KeepClean(memmap.MappableRange{Start: newSize, End: oldpgend})
		i.dataMu.Unlock()
	}
}

// ensureSharedHandle consumes opened when creation already supplied a data FD.
func (d *dentry) ensureSharedHandle(ctx context.Context, read, write, trunc bool, opened handle) error {
	i := d.inode
	i.handleMu.Lock()
	needHandle := opened.fd >= 0 || (read && !i.isReadHandleOk()) || (write && !i.isWriteHandleOk()) || trunc
	if !needHandle {
		i.handleMu.Unlock()
		return nil
	}
	h, readable, writable, err := d.openSharedHandleLocked(ctx, read, write, trunc, opened)
	if err != nil {
		i.handleMu.Unlock()
		return err
	}
	var closing [2]int32
	invalidate, upgradeFromCache, closeFDs, err := i.installSharedHandleLocked(h, readable, writable, closing[:0])
	if err != nil {
		ctx.Warningf("decorfs: install FD %d with read FD %d (read=%t write=%t): %v", h.fd, i.readFD.RacyLoad(), readable, writable, err)
		h.close(ctx)
		i.handleMu.Unlock()
		return err
	}
	i.handleMu.Unlock()
	defer func() {
		for _, fd := range closeFDs {
			_ = unix.Close(int(fd))
		}
	}()
	// Mapping invalidation precedes handleMu in the lock order.
	if upgradeFromCache {
		if err := i.upgradeMmapFromCache(ctx); err != nil {
			return err
		}
	} else if invalidate {
		i.mapsMu.Lock()
		i.mappings.InvalidateAll(memmap.InvalidateOpts{})
		i.mapsMu.Unlock()
	}
	return nil
}

// upgradeMmapFromCache transitions an inode from sentry page-cache mappings
// (mmapFD == -1) back to direct host FD mappings after readFD and writeFD are
// unified: it invalidates active fs.mf translations, flushes dirty cached pages
// to the host file, drops fs.mf cache allocations, and publishes mmapFD under
// mapsMu -> handleMu -> dataMu.
func (i *inode) upgradeMmapFromCache(ctx context.Context) error {
	i.mapsMu.Lock()
	defer i.mapsMu.Unlock()
	i.handleMu.Lock()
	defer i.handleMu.Unlock()
	i.mappings.InvalidateAll(memmap.InvalidateOpts{})
	fd := i.readFD.RacyLoad()
	if fd < 0 || fd != i.writeFD.RacyLoad() || i.mmapFD.RacyLoad() >= 0 {
		return nil
	}
	i.dataMu.Lock()
	var syncErr error
	if !i.cache.IsEmpty() {
		h := i.writeHandle()
		syncErr = fsutil.SyncDirtyAll(ctx, &i.cache, &i.dirty, i.size.Load(), i.fs.mf, h.writeFromBlocksAt)
		if syncErr == nil {
			i.cache.DropAll(i.fs.mf)
			i.dirty.RemoveAllAndAccount()
		}
	}
	i.dataMu.Unlock()
	if syncErr != nil {
		return syncErr
	}
	i.mmapFD.Store(fd)
	i.mmapFile.SetFD(int(fd))
	return nil
}

// Precondition: d.inode.handleMu is locked.
func (d *dentry) openSharedHandleLocked(ctx context.Context, read, write, trunc bool, opened handle) (handle, bool, bool, error) {
	if opened.fd >= 0 {
		return opened, read, write, nil
	}
	readable := d.inode.isReadHandleOk() || read
	writable := d.inode.isWriteHandleOk() || write
	h, err := d.openHandle(readable, writable, trunc)
	if linuxerr.Equals(linuxerr.EACCES, err) && (readable != read || writable != write) {
		// Existing handles may retain access revoked by a later host chmod.
		// Only the newly requested access must be obtainable now.
		ctx.Debugf("decorfs: opening separate read/write handles for inode %d", d.inode.ino)
		readable, writable = read, write
		h, err = d.openHandle(readable, writable, trunc)
	}
	return h, readable, writable, err
}

// installSharedHandleLocked consumes h on success. At most two descriptors
// become redundant: h after dup3 and the old separate write descriptor.
// Precondition: i.handleMu is locked.
func (i *inode) installSharedHandleLocked(h handle, read, write bool, closing []int32) (invalidate, upgradeFromCache bool, closeFDs []int32, err error) {
	if read && write && (i.readFD.RacyLoad() < 0 || i.writeFD.RacyLoad() < 0 || i.readFD.RacyLoad() != i.writeFD.RacyLoad()) {
		prevReadFD := i.readFD.RacyLoad()
		prevMmapFD := i.mmapFD.RacyLoad()
		if prevReadFD >= 0 {
			// Keep the descriptor number used by existing host mappings.
			if err := unix.Dup3(int(h.fd), int(prevReadFD), unix.O_CLOEXEC); err != nil {
				return false, false, closing, err
			}
			closing = append(closing, h.fd)
			h.fd = prevReadFD
		} else {
			i.readFD.Store(h.fd)
		}
		if previous := i.writeFD.RacyLoad(); previous != h.fd {
			if previous >= 0 {
				closing = append(closing, previous)
			}
			i.writeFD.Store(h.fd)
		}
		if prevMmapFD < 0 {
			if prevReadFD >= 0 {
				// Defer setting mmapFD until mapsMu -> handleMu invalidates
				// fs.mf translations and flushes/drops cached pages.
				return false, true, closing, nil
			}
			i.mmapFD.Store(h.fd)
			i.mmapFile.SetFD(int(h.fd))
		}
		return false, false, closing, nil
	}
	if read && i.readFD.RacyLoad() < 0 {
		i.readFD.Store(h.fd)
		if i.writeFD.RacyLoad() < 0 {
			i.mmapFD.Store(h.fd)
			i.mmapFile.SetFD(int(h.fd))
			return false, false, closing, nil
		}
		i.mmapFD.Store(-1)
		return true, false, closing, nil
	}
	if write && i.writeFD.RacyLoad() < 0 {
		i.writeFD.Store(h.fd)
		if i.readFD.RacyLoad() >= 0 {
			i.mmapFD.Store(-1)
			return true, false, closing, nil
		}
		return false, false, closing, nil
	}
	return false, false, append(closing, h.fd), nil
}

func (d *dentry) syncHostFile(ctx context.Context, dataOnly bool) error {
	d.inode.handleMu.RLock()
	defer d.inode.handleMu.RUnlock()
	return d.syncHostFileLocked(ctx, dataOnly)
}

// Preconditions: d.inode.handleMu must be locked.
func (d *dentry) syncHostFileLocked(_ context.Context, dataOnly bool) error {
	file := d.inode.hostFile()
	if file == nil {
		return unix.EIO
	}
	nativeFD := int(d.inode.writeHandle().fd)
	if nativeFD < 0 {
		nativeFD = int(d.inode.readHandle().fd)
	}
	return file.Sync(nativeFD, dataOnly)
}

func (d *dentry) syncCachedFile(ctx context.Context, forFilesystemSync bool, dataOnly bool) error {
	d.inode.handleMu.RLock()
	defer d.inode.handleMu.RUnlock()
	if d.inode.isWriteHandleOk() {
		// Write back dirty mapping pages to the host file.
		d.inode.dataMu.Lock()
		h := d.inode.writeHandle()
		err := fsutil.SyncDirtyAll(ctx, &d.inode.cache, &d.inode.dirty, d.inode.size.Load(), d.inode.fs.mf, h.writeFromBlocksAt)
		d.inode.dataMu.Unlock()
		if err != nil {
			return err
		}
	}
	if err := d.syncHostFileLocked(ctx, dataOnly); err != nil {
		if !forFilesystemSync {
			return err
		}
		// Only return err if we can reasonably have expected sync to succeed
		// (d is a regular file and was opened for writing).
		if d.inode.isRegularFile() && d.inode.isWriteHandleOk() {
			return err
		}
		ctx.Debugf("decorfs.dentry.syncCachedFile: syncing non-writable or non-regular-file dentry failed: %v", err)
	}
	return nil
}

// incLinks increments link count.
func (d *dentry) incLinks() {
	if d.inode.nlink.Load() == 0 {
		return
	}
	d.inode.nlink.Add(1)
}

// decLinks decrements link count.
func (d *dentry) decLinks() {
	if d.inode.nlink.Load() == 0 {
		return
	}
	d.inode.nlink.Add(^uint32(0))
}

// Precondition: i.handleMu is locked.
func (i *inode) isReadHandleOk() bool {
	return i.readFD.RacyLoad() >= 0
}

// Precondition: i.handleMu is locked.
func (i *inode) isWriteHandleOk() bool {
	return i.writeFD.RacyLoad() >= 0
}

// Precondition: i.handleMu is locked.
func (i *inode) readHandle() handle {
	return handle{fd: i.readFD.RacyLoad()}
}

// Precondition: i.handleMu is locked.
func (i *inode) writeHandle() handle {
	return handle{fd: i.writeFD.RacyLoad()}
}

// Precondition: i.handleMu is locked.
func (i *inode) closeHostFDs() {
	realMmapFD := i.mmapFile.FD()
	readFD := int(i.readFD.RacyLoad())
	if readFD >= 0 && readFD != realMmapFD {
		_ = unix.Close(readFD)
	}
	if writeFD := int(i.writeFD.RacyLoad()); writeFD >= 0 && readFD != writeFD && writeFD != realMmapFD {
		_ = unix.Close(writeFD)
	}
	i.readFD.Store(-1)
	i.writeFD.Store(-1)
	i.mmapFD.Store(-1)
	i.mmapFile.MappableRelease()
	if i.host != nil && i.host.file != nil {
		i.host.file.Close()
		i.host.file = nil
	}
}

func (d *dentry) openHandle(read, write, trunc bool) (handle, error) {
	var flags uint32
	switch {
	case read && write:
		flags = unix.O_RDWR
	case read:
		flags = unix.O_RDONLY
	case write:
		flags = unix.O_WRONLY
	default:
		return noHandle, unix.EINVAL
	}
	if trunc {
		flags |= unix.O_TRUNC
	}
	it := d.inode.host
	return it.openHandle(flags)
}

func (i *inode) allocate(mode, offset, length uint64) error {
	if err := i.host.file.DropCapability(); err != nil {
		return err
	}

	i.handleMu.RLock()
	defer i.handleMu.RUnlock()
	return unix.Fallocate(int(i.writeFD.RacyLoad()), uint32(mode), int64(offset), int64(length))
}
