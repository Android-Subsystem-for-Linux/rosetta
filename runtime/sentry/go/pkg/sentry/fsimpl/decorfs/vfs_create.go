//go:build linux || android

package decorfs

import (
	"math"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/kernel/pipe"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func (fs *filesystem) doCreateAt(ctx context.Context, rp *vfs.ResolvingPath, dir bool, checkLandlock func(parent *dentry) error, createHostChild func(parent *dentry, name string, ds **[]*dentry) (*dentry, error), createSyntheticChild func(parent *dentry, name string) (*dentry, error)) error {
	var ds *[]*dentry
	fs.renameMu.RLock()
	defer fs.renameMuRUnlockAndCheckCaching(ctx, &ds)
	start := rp.Start().Impl().(*dentry)
	parent, err := fs.walkParentDirLocked(ctx, rp, start, &ds)
	if err != nil {
		return err
	}

	// Order of checks is important. First check if parent directory can be
	// executed, then check for existence, and lastly check if mount is writable.
	if err := parent.checkPermissions(rp.Credentials(), vfs.MayExec); err != nil {
		return err
	}
	name := rp.Component()
	if name == "." || name == ".." {
		return linuxerr.EEXIST
	}
	if parent.isDeleted() {
		return linuxerr.ENOENT
	}
	if err := fs.revalidateOne(ctx, rp.VirtualFilesystem(), parent, name, &ds); err != nil {
		return err
	}

	parent.opMu.Lock()
	defer parent.opMu.Unlock()

	if parent.inode.isSynthetic() && len(name) > linux.NAME_MAX {
		return linuxerr.ENAMETOOLONG
	}
	// Check for existence only if caching information is available. Otherwise,
	// don't check for existence just yet. We will check for existence if the
	// checks for writability fail below. The native creation also checks existence.
	parent.childrenMu.Lock()
	if child, ok := parent.children[name]; ok && child != nil {
		parent.childrenMu.Unlock()
		return linuxerr.EEXIST
	}
	if parent.childrenSet != nil {
		if _, ok := parent.childrenSet[name]; ok {
			parent.childrenMu.Unlock()
			return linuxerr.EEXIST
		}
	}
	parent.childrenMu.Unlock()
	checkExistence := func() error {
		if child, err := fs.getChildLocked(parent, name, false /* checkForRace */, &ds); err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
			return err
		} else if child != nil {
			return linuxerr.EEXIST
		}
		return nil
	}

	mnt := rp.Mount()
	if err := mnt.CheckBeginWrite(); err != nil {
		// Existence check takes precedence.
		if existenceErr := checkExistence(); existenceErr != nil {
			return existenceErr
		}
		return err
	}
	defer mnt.EndWrite()

	if err := parent.checkPermissions(rp.Credentials(), vfs.MayWrite); err != nil {
		// Existence check takes precedence.
		if existenceErr := checkExistence(); existenceErr != nil {
			return existenceErr
		}
		return err
	}
	if !dir && rp.MustBeDir() {
		return linuxerr.ENOENT
	}
	if err := checkLandlock(parent); err != nil {
		// Existence check takes precedence.
		if existenceErr := checkExistence(); existenceErr != nil {
			return existenceErr
		}
		return err
	}
	if parent.inode.isSynthetic() {
		if createSyntheticChild == nil {
			return linuxerr.EPERM
		}
		child, err := createSyntheticChild(parent, name)
		if err != nil {
			return err
		}
		parent.childrenMu.Lock()
		parent.cacheNewChildLocked(child, name)
		parent.syntheticChildren++
		parent.clearDirentsLocked()
		parent.childrenMu.Unlock()
		parent.touchCMtime()
		ev := linux.IN_CREATE
		if dir {
			ev |= linux.IN_ISDIR
		}
		parent.inode.watches.Notify(withCheckCachingList(ctx, &ds), name, uint32(ev), 0, vfs.InodeEvent, false /* unlinked */)
		return nil
	}
	// An uncached name may exist on the host; native creation decides EEXIST.
	child, err := createHostChild(parent, name, &ds)
	if err != nil {
		return err
	}
	parent.childrenMu.Lock()
	parent.cacheNewChildLocked(child, name)
	parent.clearDirentsLocked()
	if child.inode.isSynthetic() {
		parent.syntheticChildren++
		ds = appendDentry(ds, parent)
	} else {
		appendNewChildDentry(&ds, parent, child)
	}

	parent.childrenMu.Unlock()
	if parent.inode.fs.exclusive {
		parent.touchCMtime()
		if dir {
			parent.incLinks()
		}
	}
	ev := linux.IN_CREATE
	if dir {
		ev |= linux.IN_ISDIR
	}
	parent.inode.watches.Notify(withCheckCachingList(ctx, &ds), name, uint32(ev), 0, vfs.InodeEvent, false /* unlinked */)
	return nil
}

// LinkAt implements vfs.FilesystemImpl.LinkAt.
func (fs *filesystem) LinkAt(ctx context.Context, rp *vfs.ResolvingPath, vd vfs.VirtualDentry) error {
	err := fs.doCreateAt(ctx, rp, false /* dir */, func(parent *dentry) error {
		if rp.Mount() != vd.Mount() {
			return nil
		}
		d := vd.Dentry().Impl().(*dentry)
		mode := linux.FileMode(d.inode.mode.Load())
		if err := vfs.MayLink(rp.Credentials(), mode, nil, auth.KUID(d.inode.uid.Load()), auth.KGID(d.inode.gid.Load())); err != nil {
			return err
		}
		return rp.CheckLandlockLink(ctx, &parent.vfsd, d.inode.landlockFileType(), d.parent.Load() == parent)
	}, func(parent *dentry, name string, _ **[]*dentry) (*dentry, error) {
		if rp.Mount() != vd.Mount() {
			return nil, linuxerr.EXDEV
		}
		d := vd.Dentry().Impl().(*dentry)
		if d.isDir() {
			return nil, linuxerr.EPERM
		}
		if d.inode.nlink.Load() == 0 {
			return nil, linuxerr.ENOENT
		}
		if d.inode.nlink.Load() == math.MaxUint32 {
			return nil, linuxerr.EMLINK
		}
		if d.inode.isSynthetic() {
			return nil, linuxerr.EOPNOTSUPP
		}
		file, err := parent.inode.file.Link(d.inode.file, name)
		if err != nil {
			return nil, err
		}
		return fs.newHostDentry(file)
	}, nil)

	if err == nil {
		// Success!
		target := vd.Dentry().Impl().(*dentry)
		target.incLinks()
		if fs.exclusive {
			target.touchCtime()
		}
	}

	return err
}

// MkdirAt implements vfs.FilesystemImpl.MkdirAt.
func (fs *filesystem) MkdirAt(ctx context.Context, rp *vfs.ResolvingPath, opts vfs.MkdirOptions) error {
	creds := rp.Credentials()
	return fs.doCreateAt(ctx, rp, true /* dir */, func(parent *dentry) error {
		return rp.CheckLandlockCreate(ctx, &parent.vfsd, linux.ModeDirectory)
	}, func(parent *dentry, name string, _ **[]*dentry) (*dentry, error) {
		// If the parent is a setgid directory, use the parent's GID
		// rather than the caller's and enable setgid.
		kgid := creds.FilesystemKGID
		mode := opts.Mode
		if parent.inode.mode.Load()&linux.S_ISGID != 0 {
			kgid = auth.KGID(parent.inode.gid.Load())
			mode |= linux.S_ISGID
		}

		var child *dentry
		file, err := parent.inode.file.Mkdir(name, uint32(mode), uint32(creds.FilesystemKUID), uint32(kgid))
		if err == nil {
			child, err = fs.newHostDentry(file)
		}
		if err == nil {
			child.forMountpoint = opts.ForSyntheticMountpoint
			return child, nil
		}

		if !opts.ForSyntheticMountpoint || linuxerr.Equals(linuxerr.EEXIST, err) {
			return nil, err
		}
		ctx.Infof("Failed to create host directory %q: %v; falling back to synthetic directory", name, err)
		child = fs.newSyntheticDentry(&createSyntheticOpts{
			name: name,
			mode: linux.S_IFDIR | opts.Mode,
			kuid: creds.FilesystemKUID,
			kgid: creds.FilesystemKGID,
		})

		return child, nil
	}, func(parent *dentry, name string) (*dentry, error) {
		if !opts.ForSyntheticMountpoint {
			// Can't create non-synthetic files in synthetic directories.
			return nil, linuxerr.EPERM
		}
		child := fs.newSyntheticDentry(&createSyntheticOpts{
			name: name,
			mode: linux.S_IFDIR | opts.Mode,
			kuid: creds.FilesystemKUID,
			kgid: creds.FilesystemKGID,
		})
		parent.incLinks()
		return child, nil
	})
}

// MknodAt implements vfs.FilesystemImpl.MknodAt.
func (fs *filesystem) MknodAt(ctx context.Context, rp *vfs.ResolvingPath, opts vfs.MknodOptions) error {
	return fs.doCreateAt(ctx, rp, false /* dir */, func(parent *dentry) error {
		return rp.CheckLandlockMknod(ctx, &parent.vfsd, &opts)
	}, func(parent *dentry, name string, ds **[]*dentry) (*dentry, error) {
		creds := rp.Credentials()
		if child, err := parent.inode.mknod(ctx, name, creds, &opts, parent); err == nil {
			return child, nil
		} else if !linuxerr.Equals(linuxerr.EPERM, err) {
			return nil, err
		}

		// EPERM means that decorfs does not allow creating a socket or pipe. Fallback
		// to creating a synthetic one, i.e. one that is kept entirely in memory.

		// Check that we're not overriding an existing file with a synthetic one.
		_, _, err := fs.stepLocked(ctx, resolvingPathFull(rp), parent, false /* mayFollowSymlinks */, ds) // +checklocksforce: parent.opMu taken by doCreateAt.
		switch {
		case err == nil:
			// Step succeeded, another file exists.
			return nil, linuxerr.EEXIST
		case !linuxerr.Equals(linuxerr.ENOENT, err):
			// Schrödinger. hostFile/Cat may or may not exist.
			return nil, err
		}

		switch opts.Mode.FileType() {
		case linux.S_IFSOCK:
			return fs.newSyntheticDentry(&createSyntheticOpts{
				name:     name,
				mode:     opts.Mode,
				kuid:     creds.FilesystemKUID,
				kgid:     creds.FilesystemKGID,
				endpoint: opts.Endpoint,
			}), nil
		case linux.S_IFIFO:
			return fs.newSyntheticDentry(&createSyntheticOpts{
				name: name,
				mode: opts.Mode,
				kuid: creds.FilesystemKUID,
				kgid: creds.FilesystemKGID,
				pipe: pipe.NewVFSPipe(true /* isNamed */, pipe.DefaultPipeSize),
			}), nil
		}
		// Retain error from decorfs if synthetic file cannot be created internally.
		return nil, linuxerr.EPERM
	}, nil)
}

func (i *inode) mknod(ctx context.Context, name string, creds *auth.Credentials, opts *vfs.MknodOptions, d *dentry) (*dentry, error) {
	if _, ok := opts.Endpoint.(transport.HostBoundEndpoint); ok {
		return i.bindAt(ctx, name, creds, opts, d)
	}
	file, err := i.file.Mknod(name, uint32(opts.Mode), uint32(creds.FilesystemKUID), uint32(creds.FilesystemKGID), opts.DevMinor, opts.DevMajor)
	if err != nil {
		return nil, err
	}
	return i.fs.newHostDentry(file)
}

// SymlinkAt implements vfs.FilesystemImpl.SymlinkAt.
func (fs *filesystem) SymlinkAt(ctx context.Context, rp *vfs.ResolvingPath, target string) error {
	return fs.doCreateAt(ctx, rp, false /* dir */, func(parent *dentry) error {
		return rp.CheckLandlockCreate(ctx, &parent.vfsd, linux.ModeSymlink)
	}, func(parent *dentry, name string, _ **[]*dentry) (*dentry, error) {
		creds := rp.Credentials()
		file, err := parent.inode.file.Symlink(name, target, uint32(creds.FilesystemKUID), uint32(creds.FilesystemKGID))
		if err != nil {
			return nil, err
		}
		return fs.newHostDentry(file)
	}, nil)
}
