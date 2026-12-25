//go:build linux || android

package decorfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
)

// Preconditions: i.metadataMu must be locked.
func (i *inode) updateSizeLocked(newSize uint64) {
	oldSize := i.size.RacyLoad()
	i.size.Store(newSize)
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
	}
}

// ensureSharedHandle consumes openedFD (when >= 0) if creation already supplied a data FD.
func (d *dentry) ensureSharedHandle(ctx context.Context, read, write, trunc bool, openedFD int32) error {
	i := d.inode
	i.handleMu.Lock()
	needHandle := openedFD >= 0 || (read && !i.isReadHandleOk()) || (write && !i.isWriteHandleOk()) || (read && write && i.readFD.RacyLoad() != i.writeFD.RacyLoad()) || trunc
	if !needHandle {
		i.handleMu.Unlock()
		return nil
	}
	fd, readable, writable, err := d.openSharedHandleLocked(ctx, read, write, trunc, openedFD)
	if err != nil {
		i.handleMu.Unlock()
		return err
	}
	var closing [2]int32
	closeFDs, err := i.installSharedHandleLocked(fd, readable, writable, closing[:0])
	if err != nil {
		ctx.Warningf("decorfs: install FD %d with read FD %d (read=%t write=%t): %v", fd, i.readFD.RacyLoad(), readable, writable, err)
		if fd >= 0 {
			_ = unix.Close(int(fd))
		}
		i.handleMu.Unlock()
		return err
	}
	i.handleMu.Unlock()
	for _, cfd := range closeFDs {
		_ = unix.Close(int(cfd))
	}
	return nil
}

// Precondition: d.inode.handleMu is locked.
func (d *dentry) openSharedHandleLocked(ctx context.Context, read, write, trunc bool, openedFD int32) (int32, bool, bool, error) {
	if openedFD >= 0 {
		return openedFD, read, write, nil
	}
	readable := d.inode.isReadHandleOk() || read
	writable := d.inode.isWriteHandleOk() || write
	fd, err := d.openHandle(readable, writable, trunc)
	if linuxerr.Equals(linuxerr.EACCES, err) && (readable != read || writable != write) {
		// Existing handles may retain access revoked by a later host chmod.
		// Only the newly requested access must be obtainable now.
		ctx.Debugf("decorfs: opening separate read/write handles for inode %d", d.inode.ino)
		readable, writable = read, write
		fd, err = d.openHandle(readable, writable, trunc)
	}
	return fd, readable, writable, err
}

// installSharedHandleLocked consumes fd on success. At most two descriptors
// become redundant: fd after dup3 and the old separate write descriptor.
// Precondition: i.handleMu is locked.
func (i *inode) installSharedHandleLocked(fd int32, read, write bool, closing []int32) ([]int32, error) {
	if read && write && (i.readFD.RacyLoad() < 0 || i.writeFD.RacyLoad() < 0 || i.readFD.RacyLoad() != i.writeFD.RacyLoad()) {
		prevReadFD := i.readFD.RacyLoad()
		if prevReadFD >= 0 {
			// Keep the descriptor number used by existing host mappings.
			if err := unix.Dup3(int(fd), int(prevReadFD), unix.O_CLOEXEC); err != nil {
				return closing, err
			}
			closing = append(closing, fd)
			fd = prevReadFD
		} else {
			i.mmapFile.SetFD(int(fd))
			i.readFD.Store(fd)
		}
		if previous := i.writeFD.RacyLoad(); previous != fd {
			if previous >= 0 {
				closing = append(closing, previous)
			}
			i.writeFD.Store(fd)
		}
		return closing, nil
	}
	if read && i.readFD.RacyLoad() < 0 {
		i.mmapFile.SetFD(int(fd))
		i.readFD.Store(fd)
		return closing, nil
	}
	if write && i.writeFD.RacyLoad() < 0 {
		i.writeFD.Store(fd)
		return closing, nil
	}
	return append(closing, fd), nil
}

func (d *dentry) syncHostFile(ctx context.Context, dataOnly bool) error {
	d.inode.handleMu.RLock()
	defer d.inode.handleMu.RUnlock()
	return d.syncHostFileLocked(ctx, dataOnly)
}

// Preconditions: d.inode.handleMu must be locked.
func (d *dentry) syncHostFileLocked(_ context.Context, dataOnly bool) error {
	if d.inode.file == nil {
		return unix.EIO
	}
	nativeFD := int(d.inode.writeFD.RacyLoad())
	if nativeFD < 0 {
		nativeFD = int(d.inode.readFD.RacyLoad())
	}
	return d.inode.file.Sync(nativeFD, dataOnly)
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
	i.mmapFile.MappableRelease()
	if i.file != nil {
		i.file.Close()
		i.file = nil
	}
}

func (d *dentry) openHandle(read, write, trunc bool) (int32, error) {
	var flags uint32
	switch {
	case read && write:
		flags = unix.O_RDWR
	case read:
		flags = unix.O_RDONLY
	case write:
		flags = unix.O_WRONLY
	default:
		return -1, unix.EINVAL
	}
	if trunc {
		flags |= unix.O_TRUNC
	}
	fd, err := d.inode.file.Open(flags)
	if err != nil {
		return -1, err
	}
	return int32(fd), nil
}
