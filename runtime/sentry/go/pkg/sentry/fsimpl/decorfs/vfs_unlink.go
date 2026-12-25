//go:build linux || android

package decorfs

import (
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/refs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func (fs *filesystem) unlinkAt(ctx context.Context, rp *vfs.ResolvingPath, dir bool) error {
	var ds *[]*dentry
	fs.renameMu.RLock()
	// We need to DecRef outside of fs.renameMu because forgetting a dead
	// mountpoint could result in this filesystem being released which acquires
	// fs.renameMu.
	var toDecRef []refs.RefCounter
	defer func() {
		for _, ref := range toDecRef {
			ref.DecRef(ctx)
		}
	}()
	defer fs.renameMuRUnlockAndCheckCaching(ctx, &ds)
	start := rp.Start().Impl().(*dentry)
	parent, err := fs.walkParentDirLocked(ctx, rp, start, &ds)
	if err != nil {
		return err
	}
	if err := parent.checkPermissions(rp.Credentials(), vfs.MayWrite|vfs.MayExec); err != nil {
		return err
	}
	if err := rp.Mount().CheckBeginWrite(); err != nil {
		return err
	}
	defer rp.Mount().EndWrite()

	name := rp.Component()
	if dir {
		if name == "." {
			return linuxerr.EINVAL
		}
		if name == ".." {
			return linuxerr.ENOTEMPTY
		}
	} else if name == "." || name == ".." {
		return linuxerr.EISDIR
	}

	vfsObj := rp.VirtualFilesystem()
	if err := fs.revalidateOne(ctx, vfsObj, parent, rp.Component(), &ds); err != nil {
		return err
	}

	mntns := vfs.MountNamespaceFromContext(ctx)
	defer mntns.DecRef(ctx)

	parent.opMu.Lock()
	defer parent.opMu.Unlock()

	parent.childrenMu.Lock()
	if parent.childrenSet != nil {
		if _, ok := parent.childrenSet[name]; !ok {
			parent.childrenMu.Unlock()
			return linuxerr.ENOENT
		}
	}
	parent.childrenMu.Unlock()

	if vfs.LandlockDomainOf(rp.Credentials()) != nil {
		// Look the child up before the Landlock check, so that a missing
		// child fails with ENOENT rather than with the denial. Callers
		// without a domain do not pay for the lookup.
		if _, err := fs.getChildLocked(parent, name, false /* checkForRace */, &ds); err != nil {
			return err
		}
		removeAccessFS := uint64(linux.LANDLOCK_ACCESS_FS_REMOVE_FILE)
		if dir {
			removeAccessFS = linux.LANDLOCK_ACCESS_FS_REMOVE_DIR
		}
		if err := rp.CheckLandlock(ctx, &parent.vfsd, removeAccessFS); err != nil {
			return err
		}
	}

	// Load child if sticky bit is set because we need to determine whether
	// deletion is allowed.
	var child *dentry
	if parent.inode.mode.Load()&linux.ModeSticky == 0 {
		parent.childrenMu.Lock()
		var cached bool
		child, cached = parent.children[name]
		parent.childrenMu.Unlock()
		if cached && child == nil && fs.exclusive {
			return linuxerr.ENOENT
		}
	} else {
		child, err = fs.getChildLocked(parent, name, false /* checkForRace */, &ds)
		if err != nil {
			return err
		}
		if err := parent.mayDelete(rp.Credentials(), child); err != nil {
			return err
		}
	}

	// If a child dentry exists, prepare to delete it. This should fail if it is
	// a mount point. We detect mount points by speculatively calling
	// PrepareDeleteDentry, which fails if child is a mount point.
	//
	// Also note that if child is nil, then it can't be a mount point.
	if child != nil {
		// Hold child.childrenMu so we can check child.children and
		// child.syntheticChildren. We don't access these fields until a bit later,
		// but locking child.childrenMu after calling vfs.PrepareDeleteDentry() would
		// create an inconsistent lock ordering between dentry.childrenMu and
		// vfs.Dentry.mu (in the VFS lock order, it would make dentry.childrenMu both "a
		// FilesystemImpl lock" and "a lock acquired by a FilesystemImpl between
		// PrepareDeleteDentry and CommitDeleteDentry). To avoid this, lock
		// child.childrenMu before calling PrepareDeleteDentry.
		child.childrenMu.Lock()
		defer child.childrenMu.Unlock()
		if err := vfsObj.PrepareDeleteDentry(mntns, &child.vfsd); err != nil {
			return err
		}
	}
	flags := uint32(0)
	// If a dentry exists, use it for best-effort checks on its deletability.
	if dir {
		if child != nil {
			// child must be an empty directory.
			if child.syntheticChildren != 0 { // +checklocksforce: child.childrenMu is held if child != nil.
				vfsObj.AbortDeleteDentry(&child.vfsd) // +checklocksforce: PrepareDeleteDentry called if child != nil.
				return linuxerr.ENOTEMPTY
			}
			// Native unlink checks the host directory. Synthetic directories
			// have no host namespace, so their children are checked here.
			if child.inode.isSynthetic() {
				if !child.isDir() {
					vfsObj.AbortDeleteDentry(&child.vfsd) // +checklocksforce: see above.
					return linuxerr.ENOTDIR
				}
				for _, grandchild := range child.children { // +checklocksforce: child.childrenMu is held if child != nil.
					if grandchild != nil {
						vfsObj.AbortDeleteDentry(&child.vfsd) // +checklocksforce: see above.
						return linuxerr.ENOTEMPTY
					}
				}
			}
		}
		flags = linux.AT_REMOVEDIR
	} else {
		// child must be a non-directory file.
		if child != nil && child.isDir() {
			vfsObj.AbortDeleteDentry(&child.vfsd) // +checklocksforce: see above.
			return linuxerr.EISDIR
		}
		if rp.MustBeDir() {
			if child != nil {
				vfsObj.AbortDeleteDentry(&child.vfsd) // +checklocksforce: see above.
			}
			return linuxerr.ENOTDIR
		}
	}
	if parent.inode.isSynthetic() {
		if child == nil {
			return linuxerr.ENOENT
		}
	} else if child == nil || !child.inode.isSynthetic() {
		if err := parent.inode.file.Unlink(name, flags); err != nil {
			if child != nil {
				vfsObj.AbortDeleteDentry(&child.vfsd) // +checklocksforce: see above.
			}
			return err
		}
	}

	nctx := withCheckCachingList(ctx, &ds)
	if !dir {
		var cw *vfs.Watches
		if child != nil {
			cw = &child.inode.watches
		}
		vfs.InotifyRemoveChild(nctx, cw, &parent.inode.watches, name)
	}

	parent.childrenMu.Lock()
	defer parent.childrenMu.Unlock()

	if child != nil {
		toDecRef = vfsObj.CommitDeleteDentry(ctx, &child.vfsd) // +checklocksforce: see above.
		child.setDeleted()
		if dir {
			child.inode.nlink.Store(0)
		} else {
			child.decLinks()
			if fs.exclusive && !child.inode.isSynthetic() {
				child.touchCtime()
			}
		}
		// If an extra reference is held on child as described by the comment
		// for dentry.refs, drop that reference now. We can't race with another
		// fs.unlinkAt() or invalidation since parent.opMu has been locked for
		// writing since before we obtained child, and we can't race with
		// fs.RenameAt() since fs.renameMu has been locked since before we
		// obtained child.
		if child.inode.isSynthetic() {
			parent.syntheticChildren--
			child.decRefNoCaching()
		} else if child.inode.endpoint != nil {
			child.decRefNoCaching()
		}
		if dir && child.refs.Load() == 0 {
			// Linux sends the parent's IN_DELETE|IN_ISDIR at rmdir() time,
			// but sends the child's IN_DELETE_SELF/IN_IGNORED when the
			// last reference is dropped. refs==0 means no extra refs
			// remain, so emit the child notifications now. Otherwise
			// defer to destroyLocked(). HandleDeletion() is idempotent.
			child.inode.watches.HandleDeletion(nctx)
		}
		ds = appendDentry(ds, child)
	}
	if dir {
		parent.inode.watches.Notify(nctx, name, linux.IN_DELETE|linux.IN_ISDIR, 0, vfs.InodeEvent, true /* unlinked */)
	}
	parent.removeChildEntryLocked(name)
	if fs.exclusive && !parent.inode.isSynthetic() {
		parent.cacheNegativeChildLocked(name)
	}
	if parent.inode.isSynthetic() || fs.exclusive {
		parent.clearDirentsLocked()
		parent.touchCMtime()
		if dir {
			parent.decLinks()
		}
	}
	return nil
}

// RenameAt implements vfs.FilesystemImpl.RenameAt.
func (fs *filesystem) RenameAt(ctx context.Context, rp *vfs.ResolvingPath, oldParentVD vfs.VirtualDentry, oldName string, opts vfs.RenameOptions) error {
	// Resolve newParent first to verify that it's on this Mount.
	var ds *[]*dentry
	fs.renameMu.Lock()
	// We need to DecRef outside of fs.mu because forgetting a dead mountpoint
	// could result in this filesystem being released which acquires fs.mu.
	var toDecRef []refs.RefCounter
	defer func() {
		for _, ref := range toDecRef {
			ref.DecRef(ctx)
		}
	}()
	defer fs.renameMuUnlockAndCheckCaching(ctx, &ds)
	newParent, err := fs.walkParentDirLocked(ctx, rp, rp.Start().Impl().(*dentry), &ds)
	if err != nil {
		return err
	}

	if err := vfs.CheckRenameFlags(opts.Flags); err != nil {
		return err
	}
	exchange := opts.Flags&linux.RENAME_EXCHANGE != 0

	newName := rp.Component()
	if newName == "." || newName == ".." {
		if opts.Flags&linux.RENAME_NOREPLACE != 0 {
			return linuxerr.EEXIST
		}
		return linuxerr.EBUSY
	}
	if newParent.inode.isSynthetic() && len(newName) > linux.NAME_MAX {
		return linuxerr.ENAMETOOLONG
	}
	mnt := rp.Mount()
	if mnt != oldParentVD.Mount() {
		return linuxerr.EXDEV
	}
	if err := mnt.CheckBeginWrite(); err != nil {
		return err
	}
	defer mnt.EndWrite()

	oldParent := oldParentVD.Dentry().Impl().(*dentry)
	if !oldParent.inode.isSynthetic() {
		if err := oldParent.inode.refreshIfNeeded(ctx); err != nil {
			return err
		}
	}
	creds := rp.Credentials()
	if err := oldParent.checkPermissions(creds, vfs.MayWrite|vfs.MayExec); err != nil {
		return err
	}
	if oldParent != newParent {
		if err := newParent.checkPermissions(creds, vfs.MayExec); err != nil {
			return err
		}
	}

	vfsObj := rp.VirtualFilesystem()
	if err := fs.revalidateOne(ctx, vfsObj, newParent, newName, &ds); err != nil {
		return err
	}
	if err := fs.revalidateOne(ctx, vfsObj, oldParent, oldName, &ds); err != nil {
		return err
	}

	// We need a dentry representing the renamed file since, if it's a
	// directory, we need to check for write permission on it.
	oldParent.opMu.Lock()
	defer oldParent.opMu.Unlock()
	renamed, err := fs.getChildLocked(oldParent, oldName, false /* checkForRace */, &ds)
	if err != nil {
		return err
	}
	if renamed.isDir() {
		if renamed == newParent || genericIsAncestorDentry(fs, renamed, newParent) {
			return linuxerr.EINVAL
		}
	} else {
		if !exchange && (opts.MustBeDir || rp.MustBeDir()) {
			return linuxerr.ENOTDIR
		}
	}

	if oldParent != newParent {
		newParent.opMu.Lock()
		defer newParent.opMu.Unlock()
	}
	if newParent.isDeleted() {
		return linuxerr.ENOENT
	}
	replaced, err := fs.getChildLocked(newParent, newName, false /* checkForRace */, &ds) // +checklocksforce: newParent.opMu taken if newParent != oldParent.
	if err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
		return err
	}
	if replaced != nil && opts.Flags&linux.RENAME_NOREPLACE != 0 {
		return linuxerr.EEXIST
	}
	if replaced == nil && exchange {
		// RENAME_EXCHANGE requires that the target file exist.
		return linuxerr.ENOENT
	}
	var replacedType linux.FileMode
	if replaced != nil {
		if genericIsAncestorDentry(fs, replaced, renamed) {
			if exchange {
				return linuxerr.EINVAL
			}
			return linuxerr.ENOTEMPTY
		}
		if exchange {
			if rp.MustBeDir() && !replaced.isDir() {
				return linuxerr.ENOTDIR
			}
			if opts.MustBeDir && !renamed.isDir() {
				return linuxerr.ENOTDIR
			}
		}
		replacedType = replaced.inode.landlockFileType()
	}
	if err := rp.CheckLandlockRename(ctx, &oldParent.vfsd, &newParent.vfsd, renamed.inode.landlockFileType(), replacedType, opts.Flags); err != nil {
		return err
	}
	if opts.Flags&linux.RENAME_WHITEOUT != 0 {
		return linuxerr.EINVAL
	}
	if err := oldParent.mayDelete(creds, renamed); err != nil {
		return err
	}
	if oldParent != newParent {
		if renamed.isDir() {
			if err := renamed.checkPermissions(creds, vfs.MayWrite); err != nil {
				return err
			}
		}
		if err := newParent.checkPermissions(creds, vfs.MayWrite|vfs.MayExec); err != nil {
			return err
		}
	}
	var replacedVFSD *vfs.Dentry
	if replaced != nil {
		if err := newParent.mayDelete(creds, replaced); err != nil {
			return err
		}
		replacedVFSD = &replaced.vfsd
		switch {
		case exchange:
			if oldParent != newParent && replaced.isDir() {
				// Writability is needed to change replaced's "..".
				if err := replaced.checkPermissions(creds, vfs.MayWrite); err != nil {
					return err
				}
			}
		case replaced.isDir():
			if !renamed.isDir() {
				return linuxerr.EISDIR
			}
		default:
			if rp.MustBeDir() || renamed.isDir() {
				return linuxerr.ENOTDIR
			}
		}
	}

	if oldParent == newParent && oldName == newName {
		return nil
	}
	mntns := vfs.MountNamespaceFromContext(ctx)
	defer mntns.DecRef(ctx)
	handle, err := vfsObj.PrepareRenameDentry(mntns, &renamed.vfsd, replacedVFSD)
	if err != nil {
		return err
	}

	// Update the host namespace.
	switch {
	case exchange && renamed.inode.isSynthetic() != replaced.inode.isSynthetic():
		// One side exists only in VFS while the other is a real host file.
		// Move the real file to the synthetic entry's name via RENAME_NOREPLACE.
		srcParent, srcName, dstParent, dstName := oldParent, oldName, newParent, newName
		if renamed.inode.isSynthetic() {
			srcParent, srcName, dstParent, dstName = newParent, newName, oldParent, oldName
		}
		if dstParent.inode.isSynthetic() {
			vfsObj.AbortRenameDentry(&handle, &renamed.vfsd, replacedVFSD)
			return linuxerr.EINVAL
		}
		if err := srcParent.inode.file.Rename(srcName, dstParent.inode.file, dstName, linux.RENAME_NOREPLACE); err != nil {
			vfsObj.AbortRenameDentry(&handle, &renamed.vfsd, replacedVFSD)
			return err
		}
	case !renamed.inode.isSynthetic():
		if newParent.inode.isSynthetic() {
			vfsObj.AbortRenameDentry(&handle, &renamed.vfsd, replacedVFSD)
			return linuxerr.EINVAL
		}
		if err := oldParent.inode.file.Rename(oldName, newParent.inode.file, newName, opts.Flags); err != nil {
			vfsObj.AbortRenameDentry(&handle, &renamed.vfsd, replacedVFSD)
			return err
		}
	case replaced != nil && !replaced.inode.isSynthetic() && !exchange:
		// We are replacing an existing real file with a synthetic one, so we
		// need to unlink the former.
		flags := uint32(0)
		if replaced.isDir() {
			flags = linux.AT_REMOVEDIR
		}
		if err := newParent.inode.file.Unlink(newName, flags); err != nil {
			vfsObj.AbortRenameDentry(&handle, &renamed.vfsd, replacedVFSD)
			return err
		}
	}

	// Update the dentry tree.
	newParent.childrenMu.Lock()
	defer newParent.childrenMu.Unlock()
	if oldParent != newParent {
		oldParent.childrenMu.Lock()
		defer oldParent.childrenMu.Unlock()
	}

	vfsObj.RenameBegin(&handle)
	if exchange {
		if oldParent != newParent {
			switch {
			case replaced.inode.isSynthetic() && !renamed.inode.isSynthetic():
				newParent.syntheticChildren--
				oldParent.syntheticChildren++ // +checklocksforce: oldParent.childrenMu is held if oldParent != newParent.
			case !replaced.inode.isSynthetic() && renamed.inode.isSynthetic():
				newParent.syntheticChildren++
				oldParent.syntheticChildren-- // +checklocksforce: oldParent.childrenMu is held if oldParent != newParent.
			}
			renamed.parent.Store(newParent)
			replaced.parent.Store(oldParent)
		}
		renamed.name = newName
		replaced.name = oldName
		newParent.children[newName] = renamed
		oldParent.children[oldName] = replaced // +checklocksforce: oldParent.childrenMu is held if oldParent != newParent.
		vfsObj.CommitRenameExchangeDentry(&handle, &renamed.vfsd, replacedVFSD)

		// Update metadata.
		if renamed.inode.isSynthetic() || fs.exclusive {
			renamed.touchCtime()
		}
		if replaced.inode.isSynthetic() || fs.exclusive {
			replaced.touchCtime()
		}
		if oldParent.inode.isSynthetic() || fs.exclusive {
			oldParent.clearDirentsLocked()
			oldParent.touchCMtime()
		}
		if oldParent != newParent {
			if newParent.inode.isSynthetic() || fs.exclusive {
				newParent.clearDirentsLocked()
				newParent.touchCMtime()
			}
			// If exactly one of the exchanged files is a directory, its ".."
			// entry moves from one parent directory to the other.
			if renamed.isDir() && !replaced.isDir() {
				if oldParent.inode.isSynthetic() || fs.exclusive {
					oldParent.decLinks()
				}
				if newParent.inode.isSynthetic() || fs.exclusive {
					newParent.incLinks()
				}
			} else if !renamed.isDir() && replaced.isDir() {
				if newParent.inode.isSynthetic() || fs.exclusive {
					newParent.decLinks()
				}
				if oldParent.inode.isSynthetic() || fs.exclusive {
					oldParent.incLinks()
				}
			}
		}
		// Sends notifications for both the renamed and replaced dentries.
		nctx := withCheckCachingList(ctx, &ds)
		vfs.InotifyRename(nctx, &renamed.inode.watches, &oldParent.inode.watches, &newParent.inode.watches, oldName, newName, renamed.isDir())
		vfs.InotifyRename(nctx, &replaced.inode.watches, &newParent.inode.watches, &oldParent.inode.watches, newName, oldName, replaced.isDir())
		return nil
	}
	if replaced != nil {
		replaced.setDeleted()
		if replaced.isDir() {
			replaced.inode.nlink.Store(0)
		} else if replaced.inode != renamed.inode {
			replaced.decLinks()
			if fs.exclusive && !replaced.inode.isSynthetic() {
				replaced.touchCtime()
			}
		}
		// If an extra reference is held on replaced as described by the
		// comment for dentry.refs, drop that reference now. We can't race with
		// fs.unlinkAt() or invalidation since fs.renameMu has been locked for
		// writing since before we obtained replaced.
		if replaced.inode.isSynthetic() {
			newParent.syntheticChildren--
			replaced.decRefNoCaching()
		} else if replaced.inode.endpoint != nil {
			replaced.decRefNoCaching()
		}
		ds = appendDentry(ds, replaced)
		// Remove the replaced entry from its parent's cache.
		newParent.removeChildEntryLocked(newName)
	}
	oldParent.removeChildEntryLocked(oldName) // +checklocksforce: oldParent.childrenMu is held if oldParent != newParent.
	if renamed.inode.isSynthetic() {
		oldParent.syntheticChildren--
		newParent.syntheticChildren++
	}
	// We have d.opMu for writing, so no need to check for existence of a
	// child with the given name. We could not have raced.
	newParent.cacheNewChildLocked(renamed, newName)
	oldParent.decRefNoCaching()
	if oldParent != newParent {
		ds = appendDentry(ds, newParent)
		ds = appendDentry(ds, oldParent)
	}
	toDecRef = vfsObj.CommitRenameReplaceDentry(ctx, &handle, &renamed.vfsd, replacedVFSD)

	// Update metadata.
	if renamed.inode.isSynthetic() || fs.exclusive {
		renamed.touchCtime()
	}
	if oldParent.inode.isSynthetic() || fs.exclusive {
		oldParent.clearDirentsLocked()
		oldParent.touchCMtime()
		if renamed.isDir() {
			oldParent.decLinks()
		}
	}
	if newParent.inode.isSynthetic() || fs.exclusive {
		newParent.clearDirentsLocked()
		newParent.touchCMtime()
		if renamed.isDir() && (replaced == nil || !replaced.isDir()) {
			// Increase the link count if we did not replace another directory.
			newParent.incLinks()
		}
	}
	vfs.InotifyRename(withCheckCachingList(ctx, &ds), &renamed.inode.watches, &oldParent.inode.watches, &newParent.inode.watches, oldName, newName, renamed.isDir())
	return nil
}

// RmdirAt implements vfs.FilesystemImpl.RmdirAt.
func (fs *filesystem) RmdirAt(ctx context.Context, rp *vfs.ResolvingPath) error {
	return fs.unlinkAt(ctx, rp, true /* dir */)
}

// UnlinkAt implements vfs.FilesystemImpl.UnlinkAt.
func (fs *filesystem) UnlinkAt(ctx context.Context, rp *vfs.ResolvingPath) error {
	return fs.unlinkAt(ctx, rp, false /* dir */)
}
