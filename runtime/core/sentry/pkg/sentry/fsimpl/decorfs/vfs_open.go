//go:build linux || android

package decorfs

import (
	"sync"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// OpenAt implements vfs.FilesystemImpl.OpenAt.
func (fs *filesystem) OpenAt(ctx context.Context, rp *vfs.ResolvingPath, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	// Anonymous inode publication is not part of decorfs creation/recovery.
	if opts.Flags&linux.O_TMPFILE != 0 {
		return nil, linuxerr.EOPNOTSUPP
	}
	mayCreate := opts.Flags&linux.O_CREAT != 0
	mustCreate := opts.Flags&(linux.O_CREAT|linux.O_EXCL) == (linux.O_CREAT | linux.O_EXCL)

	var ds *[]*dentry
	fs.renameMu.RLock()
	unlocked := false
	unlock := func() {
		if !unlocked {
			fs.renameMuRUnlockAndCheckCaching(ctx, &ds)
			unlocked = true
		}
	}
	defer unlock()

	start := rp.Start().Impl().(*dentry)
	if rp.Done() {
		// Reject attempts to open mount root directory with O_CREAT.
		if mayCreate && rp.MustBeDir() {
			return nil, linuxerr.EISDIR
		}
		if mustCreate {
			return nil, linuxerr.EEXIST
		}
		if rp.MustBeDir() && !start.isDir() {
			return nil, linuxerr.ENOTDIR
		}
		if !start.inode.isSynthetic() {
			// Refresh dentry's attributes before opening.
			if err := start.inode.refreshIfNeeded(ctx); err != nil {
				return nil, err
			}
		}
		start.IncRef()
		defer start.DecRef(ctx)
		unlock()
		// start is intentionally not added to ds (which would remove it from the
		// cache) because doing so regresses performance in practice.
		return start.open(ctx, rp, &opts)
	}

afterTrailingSymlink:
	parent, err := fs.walkParentDirLocked(ctx, rp, start, &ds)
	if err != nil {
		return nil, err
	}
	// Check for search permission in the parent directory.
	if err := parent.checkPermissions(rp.Credentials(), vfs.MayExec); err != nil {
		return nil, err
	}
	// Reject attempts to open directories with O_CREAT.
	if mayCreate && rp.MustBeDir() {
		return nil, linuxerr.EISDIR
	}
	if err := fs.revalidateOne(ctx, rp.VirtualFilesystem(), parent, rp.Component(), &ds); err != nil {
		return nil, err
	}
	// Determine whether or not we need to create a file.
	// NOTE(b/263297063): Don't hold opMu for writing here, to avoid
	// serializing OpenAt calls in the same directory in the common case
	// that the file exists.
	parent.opMu.RLock()
	child, followedSymlink, err := fs.stepLocked(ctx, resolvingPathFull(rp), parent, true /* mayFollowSymlinks */, &ds)
	parent.opMu.RUnlock()
	if followedSymlink {
		if mustCreate {
			// EEXIST must be returned if an existing symlink is opened with O_EXCL.
			return nil, linuxerr.EEXIST
		}
		if err != nil {
			// If followedSymlink && err != nil, then this symlink resolution error
			// must be handled by the VFS layer.
			return nil, err
		}
		start = parent
		goto afterTrailingSymlink
	}
	if linuxerr.Equals(linuxerr.ENOENT, err) && mayCreate {
		if parent.inode.isSynthetic() {
			if fs.resourceMount {
				return nil, linuxerr.EROFS
			}
			return nil, linuxerr.EPERM
		}

		// Take opMu for writing, but note that the file may have been
		// created by another goroutine since we checked for existence
		// a few lines ago. We must handle that case.
		parent.opMu.Lock()
		fd, landlockDenied, createErr := parent.createAndOpenChildLocked(ctx, rp, &opts, &ds)
		switch {
		case landlockDenied:
			// Landlock denies creating the file, but the file may exist on
			// the host although the lookup above did not find it. Look it up
			// again: if it exists, open it as an existing file, which needs no
			// LANDLOCK_ACCESS_FS_MAKE_REG.
			child, _, err = fs.stepLocked(ctx, resolvingPathFull(rp), parent, false /* mayFollowSymlinks */, &ds)
			parent.opMu.Unlock()
			if linuxerr.Equals(linuxerr.ENOENT, err) {
				return nil, createErr
			}
		case !linuxerr.Equals(linuxerr.EEXIST, createErr):
			// Either the creation was a success, or we got an
			// unexpected error. Either way we can return here.
			parent.opMu.Unlock()
			return fd, createErr
		default:
			// We raced, and now the file exists.
			if mustCreate {
				parent.opMu.Unlock()
				return nil, linuxerr.EEXIST
			}

			// Step to the file again. Since we still hold opMu for
			// writing, there can't be a race here.
			child, _, err = fs.stepLocked(ctx, resolvingPathFull(rp), parent, false /* mayFollowSymlinks */, &ds)
			parent.opMu.Unlock()
		}
	}
	if err != nil {
		return nil, err
	}
	if mustCreate {
		return nil, linuxerr.EEXIST
	}
	if rp.MustBeDir() && !child.isDir() {
		return nil, linuxerr.ENOTDIR
	}
	if fs.exclusive {
		if err := child.inode.refreshIfNeeded(ctx); err != nil {
			return nil, err
		}
	}
	child.IncRef()
	defer child.DecRef(ctx)
	unlock()
	// child is intentionally not added to ds (which would remove it from the
	// cache) because doing so regresses performance in practice.
	return child.open(ctx, rp, &opts)
}

// Used to log a rejected fifo open, once.
var logRejectedFifoOpenOnce sync.Once

// Used to log an open of an unimplemented block device, once.
var logUnimplementedBlockDevOpenOnce sync.Once

// Preconditions: The caller must hold no locks (since opening pipes may block
// indefinitely).
func (d *dentry) open(ctx context.Context, rp *vfs.ResolvingPath, opts *vfs.OpenOptions) (*vfs.FileDescription, error) {
	ats := vfs.AccessTypesForOpenFlags(opts)

	if ft := d.inode.fileType(); opts.FileExec && ft != linux.S_IFREG && ft != linux.S_IFLNK {
		// Only regular files may be executed; reject before the open can
		// block (e.g. on a FIFO with no writer), as in Linux's
		// fs/namei.c:may_open(). Symlinks are exempt so that they produce
		// ELOOP below, also per may_open().
		return nil, linuxerr.EACCES
	}
	if err := d.checkPermissions(rp.Credentials(), ats); err != nil {
		return nil, err
	}
	if err := rp.CheckOpenExistingFile(ctx, &d.vfsd, linux.FileMode(d.inode.fileType()), false /* copiesUpForWrite */, opts); err != nil {
		return nil, err
	}
	if !d.inode.isSynthetic() {
		// renameMu is locked here because it is required by d.openHandle(), which
		// is called by d.ensureSharedHandle() and d.openSpecialFile() below. It is
		// also required by d.connect() which is called by
		// d.openSocketByConnecting(). Note that opening non-synthetic pipes may
		// block, renameMu is unlocked separately in d.openSpecialFile() for pipes.
		d.inode.fs.renameMu.RLock()
		defer d.inode.fs.renameMu.RUnlock()
	}

	mnt := rp.Mount()
	trunc := opts.Flags&linux.O_TRUNC != 0 && d.inode.fileType() == linux.S_IFREG
	if trunc {
		if err := mnt.CheckBeginWrite(); err != nil {
			return nil, err
		}
		defer mnt.EndWrite()
		// Lock metadataMu *while* we open a regular file with O_TRUNC because
		// open(2) changes the host file size.
		d.inode.metadataMu.Lock()
		defer d.inode.metadataMu.Unlock()
	}

	var vfd *vfs.FileDescription
	var err error
	switch d.inode.fileType() {
	case linux.S_IFREG:
		// Exec opens need a readable handle even without read permission;
		// the sentry must read the executable to load it.
		needReadHandle := ats.MayRead() || opts.FileExec
		if err := d.ensureSharedHandle(ctx, needReadHandle, ats.MayWrite(), trunc, noHandle); err != nil {
			return nil, err
		}
		fd, err := newRegularFileFD(mnt, d, opts.Flags, rp.Credentials())
		if err != nil {
			return nil, err
		}
		vfd = &fd.vfsfd
	case linux.S_IFDIR:
		if opts.Flags&linux.O_DIRECT != 0 {
			return nil, linuxerr.EINVAL
		}
		if !d.inode.isSynthetic() {
			if err := d.ensureSharedHandle(ctx, ats&vfs.MayRead != 0, false /* write */, false /* trunc */, noHandle); err != nil {
				return nil, err
			}
		}
		fd := &directoryFD{}
		fd.Init(&d.inode.locks)
		if err := fd.vfsfd.Init(fd, opts.Flags, rp.Credentials(), mnt, &d.vfsd, &vfs.FileDescriptionOptions{
			UseDentryMetadata: d.inode.fs.resourceMount,
		}); err != nil {
			return nil, err
		}
		return &fd.vfsfd, nil
	case linux.S_IFLNK:
		// Can't open symlinks without O_PATH, which is handled at the VFS layer.
		return nil, linuxerr.ELOOP
	case linux.S_IFSOCK:
		if d.inode.isSynthetic() {
			return nil, linuxerr.ENXIO
		}
	case linux.S_IFIFO:
		if d.inode.isSynthetic() {
			return d.inode.pipe.Open(ctx, mnt, &d.vfsd, opts.Flags, &d.inode.locks)
		}
		if !d.inode.fs.hostFIFO.AllowOpen() {
			logRejectedFifoOpenOnce.Do(func() {
				log.Warningf("Rejecting attempt to open fifo/pipe from host filesystem: %q. If you want to allow this, set flag --host-fifo=open", d.name)
			})
			return nil, linuxerr.EPERM
		}
	case linux.S_IFCHR:
		d.inode.fs.renameMu.RUnlock()
		fd, err := rp.VirtualFilesystem().OpenDeviceSpecialFile(ctx, mnt, &d.vfsd, vfs.CharDevice, d.inode.rdevMajor, d.inode.rdevMinor, opts)
		d.inode.fs.renameMu.RLock()
		return fd, err
	case linux.S_IFBLK:
		// This should be unreachable: block devices are rejected at walk time
		// by host lookup and checkSupportedFileType, and cannot be created
		// via mknod. Handle the case anyway, for defense in depth: never fall
		// through to openSpecialFile (host passthrough). The sentry implements
		// no block devices (nothing registers vfs.BlockDevice), so fail with
		// ENXIO like the device registry would; this also matches Linux for a
		// block device with no driver. There is deliberately no passthrough
		// policy for block devices.
		logUnimplementedBlockDevOpenOnce.Do(func() {
			log.Warningf("Opening block device %d:%d (%q), which the sentry does not implement; the open will fail with ENXIO.", d.inode.rdevMajor, d.inode.rdevMinor, d.name)
		})
		return nil, linuxerr.ENXIO
	}

	if vfd == nil {
		if vfd, err = d.openSpecialFile(ctx, mnt, opts); err != nil {
			return nil, err
		}
	}

	if trunc {
		// If no errors occurred so far then update file size in memory. This
		// step is required even if !d.inode.isSynthetic() because
		// d.mappings has to be updated.
		// d.metadataMu has already been acquired if trunc == true.
		d.inode.updateSizeLocked(0)

		if d.inode.isSynthetic() || d.inode.fs.exclusive {
			d.touchCMtimeLocked()
		}
	}
	return vfd, err
}

// Precondition: fs.renameMu is locked.
// Preconditions:
//   - !d.inode.isSynthetic().
//   - fs.renameMu is locked. It may be released temporarily while pipe blocks.
//   - If d is a pipe, no other locks (other than fs.renameMu) should be held.
func (d *dentry) openSpecialFile(ctx context.Context, mnt *vfs.Mount, opts *vfs.OpenOptions) (*vfs.FileDescription, error) {
	ats := vfs.AccessTypesForOpenFlags(opts)
	if opts.Flags&linux.O_DIRECT != 0 {
		return nil, linuxerr.EINVAL
	}
	// HostFile.Open uses O_NONBLOCK so cancellation never waits in host open.
	//
	// NOTE(b/133875563): This makes named pipe opens racy, because the
	// mechanisms for translating nonblocking to blocking opens can only detect
	// the instantaneous presence of a peer holding the other end of the pipe
	// open, not whether the pipe was *previously* opened by a peer that has
	// since closed its end.
	isBlockingOpenOfNamedPipe := d.inode.fileType() == linux.S_IFIFO && opts.Flags&linux.O_NONBLOCK == 0
	// Exec opens need a readable handle even without read permission; the
	// sentry must read the executable to load it.
	needReadHandle := ats.MayRead() || opts.FileExec
retry:
	h, err := d.openHandle(needReadHandle, ats.MayWrite(), opts.Flags&linux.O_TRUNC != 0)
	if err != nil {
		if isBlockingOpenOfNamedPipe && ats == vfs.MayWrite && linuxerr.Equals(linuxerr.ENXIO, err) {
			// An attempt to open a named pipe with O_WRONLY|O_NONBLOCK fails
			// with ENXIO if opening the same named pipe with O_WRONLY would
			// block because there are no readers of the pipe. Release renameMu
			// while blocking.
			d.inode.fs.renameMu.RUnlock()
			err := sleepBetweenNamedPipeOpenChecks(ctx)
			d.inode.fs.renameMu.RLock()
			if err != nil {
				return nil, err
			}
			goto retry
		}
		return nil, err
	}
	if isBlockingOpenOfNamedPipe && ats == vfs.MayRead && h.fd >= 0 {
		// Release renameMu while blocking.
		d.inode.fs.renameMu.RUnlock()
		err := blockUntilNonblockingPipeHasWriter(ctx, h.fd)
		d.inode.fs.renameMu.RLock()
		if err != nil {
			h.close(ctx)
			return nil, err
		}
	}
	fd, err := newSpecialFileFD(h, mnt, d, opts.Flags, auth.CredentialsFromContext(ctx))
	if err != nil {
		h.close(ctx)
		return nil, err
	}
	return &fd.vfsfd, nil
}

// Preconditions:
//   - d.inode.fs.renameMu must be locked.
//   - d.opMu must be locked for writing.
//   - !d.inode.isSynthetic().
//
// +checklocks:d.opMu
func (d *dentry) createAndOpenChildLocked(ctx context.Context, rp *vfs.ResolvingPath, opts *vfs.OpenOptions, ds **[]*dentry) (*vfs.FileDescription, bool, error) {
	if err := d.checkPermissions(rp.Credentials(), vfs.MayWrite); err != nil {
		return nil, false, err
	}
	if d.isDeleted() {
		return nil, false, linuxerr.ENOENT
	}
	mnt := rp.Mount()
	if err := mnt.CheckBeginWrite(); err != nil {
		return nil, false, err
	}
	defer mnt.EndWrite()
	if err := rp.CheckLandlockCreateOpen(ctx, &d.vfsd, opts); err != nil {
		return nil, true, err
	}

	creds := rp.Credentials()
	name := rp.Component()
	// If the parent is a setgid directory, use the parent's GID rather
	// than the caller's.
	kgid := creds.FilesystemKGID
	if d.inode.mode.Load()&linux.S_ISGID != 0 {
		kgid = auth.KGID(d.inode.gid.Load())
	}

	child, h, err := d.inode.host.openCreate(name, opts.Flags&linux.O_ACCMODE, opts.Mode, creds.FilesystemKUID, kgid, true /* createDentry */)
	if err != nil {
		return nil, false, err
	}

	// Insert the dentry into the tree.
	d.childrenMu.Lock()
	// We have d.opMu for writing, so there can not be a cached child with
	// this name. We could not have raced.
	d.cacheNewChildLocked(child, name)
	d.clearDirentsLocked()
	appendNewChildDentry(ds, d, child)
	d.childrenMu.Unlock()
	if d.inode.fs.exclusive {
		d.touchCMtime()
	}

	d.inode.watches.Notify(withCheckCachingList(ctx, ds), name, linux.IN_CREATE, 0, vfs.PathEvent, false /* unlinked */)
	if err := child.ensureSharedHandle(ctx, vfs.MayReadFileWithOpenFlags(opts.Flags), vfs.MayWriteFileWithOpenFlags(opts.Flags), false, h); err != nil {
		return nil, false, err
	}
	fd, err := newRegularFileFD(mnt, child, opts.Flags, creds)
	if err != nil {
		return nil, false, err
	}
	fd.vfsfd.SetCreated()
	return &fd.vfsfd, false, nil
}

// ReadlinkAt implements vfs.FilesystemImpl.ReadlinkAt.
func (fs *filesystem) ReadlinkAt(ctx context.Context, rp *vfs.ResolvingPath) (string, error) {
	var ds *[]*dentry
	fs.renameMu.RLock()
	defer fs.renameMuRUnlockAndCheckCaching(ctx, &ds)
	d, err := fs.resolveLocked(ctx, rp, &ds)
	if err != nil {
		return "", err
	}
	if !d.inode.isSymlink() {
		return "", linuxerr.EINVAL
	}
	return d.inode.readlink()
}
