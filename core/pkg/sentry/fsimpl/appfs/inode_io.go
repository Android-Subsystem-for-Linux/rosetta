//go:build linux || android

package appfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
)

func (d *dentry) doAllocate(ctx context.Context, offset, length uint64, allocate func() error) error {
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()

	// Allocating a smaller size is a noop.
	size := offset + length
	if d.inode.cachedMetadataAuthoritative() && size <= d.inode.size.RacyLoad() {
		return nil
	}

	err := allocate()
	if err != nil {
		return err
	}
	d.inode.updateSizeLocked(size)
	if d.inode.cachedMetadataAuthoritative() {
		d.touchCMtimeLocked()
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
		// truncated pages have been removed from the remote file, they
		// should be dropped without being written back.
		i.dataMu.Lock()
		i.cache.Truncate(newSize, i.fs.mf)
		i.dirty.KeepClean(memmap.MappableRange{Start: newSize, End: oldpgend})
		i.dataMu.Unlock()
	}
}

func (d *dentry) ensureSharedHandle(ctx context.Context, read, write, trunc bool) error {
	// O_TRUNC unconditionally requires us to obtain a new handle (opened with
	// O_TRUNC).
	d.inode.handleMu.Lock()
	needNewHandle := (read && !d.inode.isReadHandleOk()) || (write && !d.inode.isWriteHandleOk()) || trunc
	if !needNewHandle {
		d.inode.handleMu.Unlock()
		// Current handles are sufficient.
		return nil
	}

	var fdsToCloseArr [2]int32
	fdsToClose := fdsToCloseArr[:0]
	invalidateTranslations := false
	// Get a new handle. If this file has been opened for both reading and
	// writing, try to get a single handle that is usable for both:
	//
	//	- Writable memory mappings of a host FD require that the host FD is
	//		opened for both reading and writing.
	//	- NOTE(b/141991141): Some filesystems may not ensure coherence
	//		between multiple handles for the same file.
	openReadable := d.inode.isReadHandleOk() || read
	openWritable := d.inode.isWriteHandleOk() || write
	h, err := d.openHandle(ctx, openReadable, openWritable, trunc)
	if linuxerr.Equals(linuxerr.EACCES, err) && (openReadable != read || openWritable != write) {
		// It may not be possible to use a single handle for both
		// reading and writing, since permissions on the file may have
		// changed to e.g. disallow reading after previously being
		// opened for reading. In this case, we have no choice but to
		// use separate handles for reading and writing.
		ctx.Debugf("appfs.dentry.ensureSharedHandle: bifurcating read/write handles for dentry %p", d)
		openReadable = read
		openWritable = write
		h, err = d.openHandle(ctx, openReadable, openWritable, trunc)
	}
	if err != nil {
		d.inode.handleMu.Unlock()
		return err
	}

	// Update d.inode.readFD and d.inode.writeFD
	if h.fd >= 0 {
		if openReadable && openWritable && (d.inode.readFD.RacyLoad() < 0 || d.inode.writeFD.RacyLoad() < 0 || d.inode.readFD.RacyLoad() != d.inode.writeFD.RacyLoad()) {
			// Replace existing FDs with this one.
			if d.inode.readFD.RacyLoad() >= 0 {
				// We already have a readable FD that may be in use by
				// concurrent callers of d.inode.mmapFile.FD(). Use dup3 to
				// make the old file descriptor refer to the new file
				// description, then close the new file descriptor (which is no
				// longer needed).
				if err := unix.Dup3(int(h.fd), int(d.inode.readFD.RacyLoad()), unix.O_CLOEXEC); err != nil {
					oldFD := d.inode.readFD.RacyLoad()
					d.inode.handleMu.Unlock()
					ctx.Warningf("appfs.dentry.ensureSharedHandle: failed to dup fd %d to fd %d: %v", h.fd, oldFD, err)
					h.close(ctx)
					return err
				}
				// If overlayfsStaleRead is in effect, then the new FD may not
				// be coherent with the existing one, so we have no choice but
				// to switch to mappings of the new FD in both the application
				// and sentry. Otherwise, racing callers of
				// d.inode.mmapFile.FD() may use the old or new file
				// description, but this doesn't matter since they refer to the
				// same file, and any racing mappings must be read-only. Thus
				// we can avoid invalidating existing translations, which is
				// expensive.
				fdsToClose = append(fdsToClose, h.fd)
				h.fd = d.inode.readFD.RacyLoad()
			} else {
				d.inode.readFD.Store(h.fd)
			}
			if oldWriteFD := d.inode.writeFD.RacyLoad(); oldWriteFD != h.fd {
				if oldWriteFD >= 0 {
					fdsToClose = append(fdsToClose, oldWriteFD)
				}
				d.inode.writeFD.Store(h.fd)
			}
			// d.inode.mmapFD may be negative, or equal to the old value of
			// d.inode.readFD. (It cannot be equal to the old value of
			// d.inode.writeFD unless that old value is negative, since
			// d.inode.mmapFD can't be set to a write-only FD.) In the latter
			// case, we already dup3'd h.fd over d.inode.readFD. So we only
			// need to handle the former case here.
			if d.inode.mmapFD.RacyLoad() < 0 {
				d.inode.mmapFD.Store(h.fd)
				d.inode.mmapFile.SetFD(int(h.fd))
			}
		} else if openReadable && d.inode.readFD.RacyLoad() < 0 {
			readHandleWasOk := d.inode.isReadHandleOk()
			d.inode.readFD.Store(h.fd)
			// If the file has not been opened for writing, the new FD may
			// be used for read-only memory mappings. If the file was
			// previously opened for reading (without an FD), then existing
			// translations of the file may use the internal page cache;
			// invalidate those mappings.
			if !d.inode.isWriteHandleOk() {
				invalidateTranslations = readHandleWasOk
				d.inode.mmapFD.Store(h.fd)
				d.inode.mmapFile.SetFD(int(h.fd))
			}
		} else if openWritable && d.inode.writeFD.RacyLoad() < 0 {
			d.inode.writeFD.Store(h.fd)
			if d.inode.readFD.RacyLoad() >= 0 {
				// We have an existing read-only FD, but the file has just
				// been opened for writing, so we need to start supporting
				// writable memory mappings. However, the new FD is not
				// readable, so we have no FD that can be used to create
				// writable memory mappings. Switch to using the internal
				// page cache.
				invalidateTranslations = true
				d.inode.mmapFD.Store(-1)
			}
		} else {
			// The new FD is not useful.
			fdsToClose = append(fdsToClose, h.fd)
		}
	} else if openWritable && d.inode.writeFD.RacyLoad() < 0 && d.inode.mmapFD.RacyLoad() >= 0 {
		// We have an existing read-only FD, but the file has just been
		// opened for writing, so we need to start supporting writable
		// memory mappings. However, we have no writable host FD. Switch to
		// using the internal page cache.
		invalidateTranslations = true
		d.inode.mmapFD.Store(-1)
	}

	d.inode.updateHandles(ctx, h, openReadable, openWritable)
	d.inode.handleMu.Unlock()

	if invalidateTranslations {
		// Invalidate application mappings that may be using an old FD; they
		// will be replaced with mappings using the new FD after future calls
		// to d.Translate(). This requires holding d.inode.mapsMu, which precedes
		// d.inode.handleMu in the lock order.
		d.inode.mapsMu.Lock()
		d.inode.mappings.InvalidateAll(memmap.InvalidateOpts{})
		d.inode.mapsMu.Unlock()
	}
	for _, fd := range fdsToClose {
		_ = unix.Close(int(fd))
	}

	return nil
}

func (d *dentry) syncRemoteFile(ctx context.Context, dataOnly bool) error {
	d.inode.handleMu.RLock()
	defer d.inode.handleMu.RUnlock()
	return d.syncRemoteFileLocked(ctx, dataOnly)
}

// Preconditions: d.inode.handleMu must be locked.
func (d *dentry) syncRemoteFileLocked(ctx context.Context, dataOnly bool) error {
	file := d.inode.backendFile()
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
		// Write back dirty pages to the remote file.
		d.inode.dataMu.Lock()
		h := d.inode.writeHandle()
		err := fsutil.SyncDirtyAll(ctx, &d.inode.cache, &d.inode.dirty, d.inode.size.Load(), d.inode.fs.mf, h.writeFromBlocksAt)
		d.inode.dataMu.Unlock()
		if err != nil {
			return err
		}
	}
	if err := d.syncRemoteFileLocked(ctx, dataOnly); err != nil {
		if !forFilesystemSync {
			return err
		}
		// Only return err if we can reasonably have expected sync to succeed
		// (d is a regular file and was opened for writing).
		if d.inode.isRegularFile() && d.inode.isWriteHandleOk() {
			return err
		}
		ctx.Debugf("appfs.dentry.syncCachedFile: syncing non-writable or non-regular-file dentry failed: %v", err)
	}
	return nil
}

// incLinks increments link count.
func (d *dentry) incLinks() {
	if d.inode.nlink.Load() == 0 {
		// The remote filesystem doesn't support link count.
		return
	}
	d.inode.nlink.Add(1)
}

// decLinks decrements link count.
func (d *dentry) decLinks() {
	if d.inode.nlink.Load() == 0 {
		// The remote filesystem doesn't support link count.
		return
	}
	d.inode.nlink.Add(^uint32(0))
}

// fileDescription is embedded by gofer implementations of
// vfs.FileDescriptionImpl.
//
// +stateify savable
