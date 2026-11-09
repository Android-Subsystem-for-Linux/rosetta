//go:build linux || android

package appfs

import (
	"strings"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostcompat"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/kernel/pipe"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/sync"
)

// inode represents a filesystem object.
//
// +stateify savable
type inode struct {
	// fs is the owning filesystem. fs is immutable.
	fs *filesystem

	// inoKey is used to identify this inode.
	inoKey inoKey

	// rdevMajor and rdevMinor are the device numbers reported by the
	// filesystem for device special files. They are only used to dispatch
	// opens of device special files to the sentry's device registry. Immutable.
	rdevMajor uint32
	rdevMinor uint32

	// Cached metadata; protected by metadataMu.
	// To access:
	//   - In situations where consistency is not required (like stat), these
	//     can be accessed using atomic operations only (without locking).
	//   - Lock metadataMu and can access without atomic operations.
	// To mutate:
	//   - Lock metadataMu and use atomic operations to update because we might
	//     have atomic readers that don't hold the lock.
	metadataMu sync.Mutex          `state:"nosave"`
	ino        uint64              // immutable
	mode       atomicbitops.Uint32 // type is immutable, perms are mutable
	uid        atomicbitops.Uint32 // auth.KUID, but stored as raw uint32 for sync/atomic
	gid        atomicbitops.Uint32 // auth.KGID, but ...
	blockSize  atomicbitops.Uint32 // 0 if unknown
	// Timestamps, all nsecs from the Unix epoch.
	atime atomicbitops.Int64
	mtime atomicbitops.Int64
	ctime atomicbitops.Int64
	btime atomicbitops.Int64

	// btimeValid is true if btime contains a valid value reported by the
	// underlying filesystem. statx(STATX_BTIME) on filesystems that don't
	// track creation time (e.g. NFSv4) won't set STATX_BTIME in the result
	// mask, so we cache that information here to avoid exposing a zero btime.
	btimeValid atomicbitops.Bool

	// File size, which differs from other metadata in two ways:
	//
	//	- We make a best-effort attempt to keep it up to date even if
	//		!dentry.cachedMetadataAuthoritative() for the sake of O_APPEND writes.
	//
	//	- size is protected by both metadataMu and dataMu (i.e. both must be
	//		locked to mutate it; locking either is sufficient to access it).
	size atomicbitops.Uint64
	// If this inode does not represent a synthetic file, deleted is 0, and
	// atimeDirty/mtimeDirty are non-zero, atime/mtime may have diverged from the
	// remote file's timestamps, which should be updated when this inode is
	// evicted.
	atimeDirty atomicbitops.Uint32
	mtimeDirty atomicbitops.Uint32

	// xattrCache caches xattrs when cachedMetadataAuthoritative() is true. It is
	// protected by metadataMu.
	xattrCache xattrCache `state:"nosave"`

	// nlink counts the number of hard links to this inode. It's updated and
	// accessed using atomic operations. It's not protected by metadataMu like the
	// other metadata fields.
	nlink atomicbitops.Uint32

	mapsMu sync.Mutex `state:"nosave"`

	// If this inode represents a regular file, mappings tracks mappings of
	// the file into memmap.MappingSpaces. mappings is protected by mapsMu.
	mappings memmap.MappingSet

	//	- If this i represents a regular file or directory, readFD (if not
	//    -1) is a host FD used for reads by all regularFileFDs/directoryFDs
	//    representing this inode.
	//
	//	- If this inode represents a regular file, writeFD (if not -1) is a host
	//    FD used for writes by all regularFileFDs representing this inode.
	//
	//	- If this inode represents a regular file, mmapFD is the host FD used
	//		for memory mappings. If mmapFD is -1, no such FD is available, and the
	//		internal page cache implementation is used for memory mappings instead.
	//
	// These fields are protected by handleMu. readFD, writeFD, and mmapFD are
	// additionally written using atomic memory operations, allowing them to be
	// read (albeit racily) with atomic.LoadInt32() without locking handleMu.
	//
	// readFD and writeFD may or may not be the same file descriptor. Once either
	// transitions from closed (-1) to open, it may be mutated with handleMu
	// locked, but cannot be closed until the inode is destroyed.
	//
	// readFD and writeFD may or may not be the same file descriptor. mmapFD is
	// always either -1 or equal to readFD; if the file has been opened for
	// writing, it is additionally either -1 or equal to writeFD.
	handleMu sync.RWMutex       `state:"nosave"`
	readFD   atomicbitops.Int32 `state:"nosave"`
	writeFD  atomicbitops.Int32 `state:"nosave"`
	mmapFD   atomicbitops.Int32 `state:"nosave"`

	dataMu sync.RWMutex `state:"nosave"`

	// If this inode represents a regular file that is client-cached, cache
	// maps offsets into the cached file to offsets into
	// filesystem.mfp.MemoryFile() that store the file's data. cache is
	// protected by dataMu.
	cache fsutil.FileRangeSet

	// If this inode represents a regular file that is client-cached, dirty
	// tracks dirty segments in cache. dirty is protected by dataMu.
	dirty fsutil.DirtySet

	// mmapFile implements memmap.File for mmapFD.
	//
	// Note that mmapFile.FD() does not necessarily match mmapFD. The latter
	// can transition from a non-negative FD to -1 when a write-only FD is
	// obtained for an inode previously opened read-only, but the former
	// cannot. Thus, mmapFD == -1 indicates that *new* mappings of the inode
	// must use the sentry page cache rather than mapping a host FD, while
	// mmapFile.FD() == (read-only FD) is needed to ensure that *old*
	// translations to mmapFile continue to work correctly until invalidated.
	mmapFile fsutil.MmapCachedFile

	// If this inode represents a deleted regular file, savedDeletedData is used
	// to store file data for save/restore.
	savedDeletedData []byte

	// If this inode represents a symbolic link, InteropModeShared is not in
	// effect, and haveTarget is true, target is the symlink target. haveTarget
	// and target are protected by dataMu.
	haveTarget bool
	target     string

	// If this inode represents a socket file, endpoint is the transport
	// endpoint bound to this file.
	//
	// endpoint often originates from vfs.MknodOptions.Endpoint, in which case
	// it can't be recovered if the inode is evicted from the inode cache.
	// Consequently, an extra reference is held on dentries for which endpoint
	// is non-nil to prevent eviction.
	endpoint transport.BoundEndpoint

	// If this inode represents a synthetic named pipe, pipe is the pipe
	// endpoint bound to this file.
	pipe *pipe.VFSPipe

	locks vfs.FileLocks

	// writeCount tracks write access to this inode's contents, and is used to
	// prevent a file from being written while it is being executed. See
	// vfs.WriteCount.
	writeCount vfs.WriteCount

	// Inotify watches for this inode.
	//
	// Note that inotify may behave unexpectedly in the presence of hard links,
	// because dentries corresponding to the same file have separate inotify
	// watches when they should share the same set. This is the case because it is
	// impossible for us to know for sure whether two dentries correspond to the
	// same underlying file (see the appfs filesystem section fo vfs/inotify.md for
	// a more in-depth discussion on this matter).
	watches vfs.Watches

	// refs is the reference count of the inode. A dentry holds a reference on the inode
	// it points to. rsfs is protected by fs.inodeMu.
	refs inodeRefs

	// impl is the specific inode implementation for non-synthetic dentries.
	// impl is immutable.
	//
	// If impl is nil, this inode represents a synthetic file, i.e. a
	// file that does not exist on the host filesystem. As of this writing, the
	// only files that can be synthetic are sockets, pipes, and directories.
	impl any // immutable
}

func (i *inode) init(impl any) {
	i.refs.InitRefs()
	i.mmapFile.SetFD(-1)
	// Nested impl-inheritance pattern. In memory it looks like:
	// [[ inode ] inodeImpl ]
	i.impl = impl
}

// incRef increments the reference count on the inode. The ref count is used to determine
// whether the inode can be destroyed and removed from the inode cache.
func (i *inode) incRef() {
	i.refs.IncRef()
}

func (i *inode) isSynthetic() bool {
	return i.impl == nil
}

func (i *inode) cachedMetadataAuthoritative() bool {
	return i.fs.opts.interop != InteropModeShared || i.isSynthetic()
}

func (i *inode) destroy(ctx context.Context, d *dentry) {
	i.handleMu.Lock()
	defer i.handleMu.Unlock()
	i.dataMu.Lock()

	mf := i.fs.mf
	if i.isWriteHandleOk() {
		// Write dirty pages back to the remote filesystem.
		h := i.writeHandle()
		if err := fsutil.SyncDirtyAll(ctx, &i.cache, &i.dirty, i.size.Load(), mf, h.writeFromBlocksAt); err != nil {
			log.Warningf("appfs.dentry.destroyLocked: failed to write dirty data back: %v", err)
		}
	}
	// Discard cached data.
	if !i.cache.IsEmpty() {
		mf.MarkAllUnevictable(i)
		i.cache.DropAll(mf)
		i.dirty.RemoveAllAndAccount()
	}

	i.dataMu.Unlock()

	// Close any resources held by the implementation.
	i.destroyImpl(ctx, d)

	// Close FDs, other than what is owned by i.mmapFile.
	// Can use RacyLoad() because handleMu is locked.
	realMmapFD := i.mmapFile.FD()
	readFD := int(i.readFD.RacyLoad())
	if readFD >= 0 && readFD != realMmapFD {
		_ = unix.Close(int(readFD))
	}
	if writeFD := int(i.writeFD.RacyLoad()); writeFD >= 0 && readFD != writeFD && writeFD != realMmapFD {
		_ = unix.Close(writeFD)
	}
	i.readFD.Store(-1)
	i.writeFD.Store(-1)
	i.mmapFD.Store(-1)

	i.mmapFile.MappableRelease() // eventually closes realMmapFD
}

func (d *dentry) refreshSizeLocked(ctx context.Context) error {
	d.inode.handleMu.RLock()

	// Can use RacyLoad() because handleMu is locked.
	if d.inode.writeFD.RacyLoad() < 0 {
		d.inode.handleMu.RUnlock()
		// Use a suitable FD if we don't have a writable host FD.
		return d.inode.updateMetadataLocked(ctx, noHandle)
	}

	// Using statx(2) with a minimal mask is faster than fstat(2).
	var stat unix.Statx_t
	// Can use RacyLoad() because handleMu is locked.
	err := hostcompat.Statx(int(d.inode.writeFD.RacyLoad()), "", unix.AT_EMPTY_PATH, unix.STATX_SIZE, &stat)
	d.inode.handleMu.RUnlock() // must be released before updateSizeLocked()
	if err != nil {
		return err
	}
	d.inode.updateSizeLocked(stat.Size)
	return nil
}

// Preconditions: !i.isSynthetic().
func (i *inode) updateMetadata(ctx context.Context) error {
	// d.inode.metadataMu must be locked *before* we stat so that we do not end up
	// updating stale attributes in d.updateMetadataFromStatxLocked().
	i.metadataMu.Lock()
	defer i.metadataMu.Unlock()
	return i.updateMetadataLocked(ctx, noHandle)
}

func (i *inode) fileType() uint32 {
	return i.mode.Load() & linux.S_IFMT
}

func (d *dentry) statTo(stat *linux.Statx) {
	stat.Mask = linux.STATX_TYPE | linux.STATX_MODE | linux.STATX_NLINK | linux.STATX_UID | linux.STATX_GID | linux.STATX_ATIME | linux.STATX_MTIME | linux.STATX_CTIME | linux.STATX_INO | linux.STATX_SIZE | linux.STATX_BLOCKS
	stat.Blksize = d.inode.blockSize.Load()
	stat.Nlink = d.inode.nlink.Load()
	// AppFS supplies a real link count, including zero for a live FD
	// or mapping after the last name is removed.
	if stat.Nlink == 0 && d.inode.backendFile() == nil {
		// The remote filesystem doesn't support link count; just make
		// something up. This is consistent with Linux, where
		// fs/inode.c:inode_init_always() initializes link count to 1, and
		// fs/9p/vfs_inode_dotl.c:v9fs_stat2inode_dotl() doesn't touch it if
		// it's not provided by the remote filesystem.
		stat.Nlink = 1
	}
	stat.UID = d.inode.uid.Load()
	stat.GID = d.inode.gid.Load()
	stat.Mode = uint16(d.inode.mode.Load())
	stat.Ino = uint64(d.inode.ino)
	stat.Size = d.inode.size.Load()
	// This is consistent with regularFileFD.Seek(), which treats regular files
	// as having no holes.
	stat.Blocks = (stat.Size + 511) / 512
	stat.Atime = linux.NsecToStatxTimestamp(d.inode.atime.Load())
	if d.inode.btimeValid.Load() {
		stat.Mask |= linux.STATX_BTIME
		stat.Btime = linux.NsecToStatxTimestamp(d.inode.btime.Load())
	}
	stat.Ctime = linux.NsecToStatxTimestamp(d.inode.ctime.Load())
	stat.Mtime = linux.NsecToStatxTimestamp(d.inode.mtime.Load())
	stat.DevMajor = linux.UNNAMED_MAJOR
	stat.DevMinor = d.inode.fs.devMinor
	stat.RdevMajor = d.inode.rdevMajor
	stat.RdevMinor = d.inode.rdevMinor
}

// Precondition: fs.renameMu is locked.
func (d *dentry) setStat(ctx context.Context, creds *auth.Credentials, opts *vfs.SetStatOptions, mnt *vfs.Mount) error {
	stat := &opts.Stat
	if stat.Mask == 0 {
		return nil
	}
	if stat.Mask&^(linux.STATX_MODE|linux.STATX_UID|linux.STATX_GID|linux.STATX_ATIME|linux.STATX_MTIME|linux.STATX_SIZE) != 0 {
		return linuxerr.EPERM
	}
	if d.inode.backendFile() != nil && !d.inode.cachedMetadataAuthoritative() {
		if err := d.inode.updateMetadata(ctx); err != nil {
			return err
		}
	}
	mode := linux.FileMode(d.inode.mode.Load())
	if err := vfs.CheckSetStat(ctx, creds, opts, mode, nil, auth.KUID(d.inode.uid.Load()), auth.KGID(d.inode.gid.Load())); err != nil {
		return err
	}
	if opts.NeedWritePerm {
		// truncate(2), unlike ftruncate(2), acquires write access to the file
		// and so fails with ETXTBSY if it is being executed. See
		// fs/open.c:do_sys_truncate().
		if err := d.inode.writeCount.CheckWrite(); err != nil {
			return err
		}
	}
	if err := mnt.CheckBeginWrite(); err != nil {
		return err
	}
	defer mnt.EndWrite()

	if stat.Mask&linux.STATX_SIZE != 0 {
		// Reject attempts to truncate files other than regular files, since
		// filesystem implementations may return the wrong errno.
		switch mode.FileType() {
		case linux.S_IFREG:
			// ok
		case linux.S_IFDIR:
			return linuxerr.EISDIR
		default:
			return linuxerr.EINVAL
		}
	}

	var now int64
	if d.inode.cachedMetadataAuthoritative() {
		// Truncate updates mtime.
		if stat.Mask&(linux.STATX_SIZE|linux.STATX_MTIME) == linux.STATX_SIZE {
			stat.Mask |= linux.STATX_MTIME
			stat.Mtime = linux.StatxTimestamp{
				Nsec: linux.UTIME_NOW,
			}
		}

		// Use client clocks for timestamps.
		now = d.inode.fs.clock.Now().Nanoseconds()
		if stat.Mask&linux.STATX_ATIME != 0 && stat.Atime.Nsec == linux.UTIME_NOW {
			stat.Atime = linux.NsecToStatxTimestamp(now)
		}
		if stat.Mask&linux.STATX_MTIME != 0 && stat.Mtime.Nsec == linux.UTIME_NOW {
			stat.Mtime = linux.NsecToStatxTimestamp(now)
		}
	}

	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()

	// To avoid making the SetStat RPC if UID/GID is not actually changing.
	if stat.Mask&linux.STATX_UID != 0 {
		if stat.UID == d.inode.uid.RacyLoad() {
			stat.Mask &^= linux.STATX_UID
		}
	}
	if stat.Mask&linux.STATX_GID != 0 {
		if stat.GID == d.inode.gid.RacyLoad() {
			stat.Mask &^= linux.STATX_GID
		}
	}

	if opts.ClearPrivs {
		if stat.Mask&linux.STATX_MODE != 0 {
			stat.Mode = uint16(vfs.ClearSUIDAndSGID(uint32(stat.Mode)))
		} else {
			oldMode := d.inode.mode.Load()
			if updatedMode := vfs.ClearSUIDAndSGID(oldMode); updatedMode != oldMode {
				stat.Mode = uint16(updatedMode)
				stat.Mask |= linux.STATX_MODE
			}
		}
	}

	// failureMask indicates which attributes could not be set on the remote
	// filesystem. p9 returns an error if any of the attributes could not be set
	// but that leads to inconsistency as the server could have set a few
	// attributes successfully but a later failure will cause the successful ones
	// to not be updated in the dentry cache.
	var failureMask uint32
	var failureErr error
	if !d.inode.isSynthetic() {
		if stat.Mask != 0 || (opts.ClearPrivs && d.inode.backendFile() != nil) {
			if err := d.prepareSetStat(ctx, stat); err != nil {
				return err
			}
			d.inode.handleMu.RLock()
			if stat.Mask&linux.STATX_SIZE != 0 {
				// d.inode.dataMu must be held around the update to both the remote
				// file's size and d.inode.size to serialize with writeback (which
				// might otherwise write data back up to the old d.inode.size after
				// the remote file has been truncated).
				d.inode.dataMu.Lock()
			}
			var err error
			failureMask, failureErr, err = d.setStatLocked(ctx, stat, opts.ClearPrivs)
			d.inode.handleMu.RUnlock()
			if err != nil {
				if stat.Mask&linux.STATX_SIZE != 0 {
					d.inode.dataMu.Unlock() // +checklocksforce: locked conditionally above
				}
				return err
			}
			if stat.Mask&linux.STATX_SIZE != 0 {
				if failureMask&linux.STATX_SIZE == 0 {
					// d.inode.size should be kept up to date, and privatized
					// copy-on-write mappings of truncated pages need to be
					// invalidated, even if InteropModeShared is in effect.
					d.inode.updateSizeAndUnlockDataMuLocked(stat.Size) // +checklocksforce: locked conditionally above
				} else {
					d.inode.dataMu.Unlock() // +checklocksforce: locked conditionally above
				}
			}
		}
		if d.inode.fs.opts.interop == InteropModeShared {
			if d.inode.backendFile() != nil && failureErr != nil {
				return failureErr
			}
			// A successful host mutation must be visible before the next
			// operation. In particular, write/truncate privilege clearing
			// depends on the current mode rather than a later revalidation.
			if d.inode.backendFile() != nil {
				if err := d.inode.updateMetadataLocked(ctx, noHandle); err != nil {
					return err
				}
			}
			return nil
		}
	}
	if stat.Mask&linux.STATX_MODE != 0 && failureMask&linux.STATX_MODE == 0 {
		d.inode.mode.Store(d.inode.fileType() | uint32(stat.Mode))
	}
	if stat.Mask&linux.STATX_UID != 0 && failureMask&linux.STATX_UID == 0 {
		d.inode.uid.Store(stat.UID)
	}
	if stat.Mask&linux.STATX_GID != 0 && failureMask&linux.STATX_GID == 0 {
		d.inode.gid.Store(stat.GID)
	}
	// Note that stat.Atime.Nsec and stat.Mtime.Nsec can't be UTIME_NOW because
	// if d.inode.cachedMetadataAuthoritative() then we converted stat.Atime and
	// stat.Mtime to client-local timestamps above, and if
	// !d.inode.cachedMetadataAuthoritative() then we returned after calling
	// d.file.setAttr(). For the same reason, now must have been initialized.
	if stat.Mask&linux.STATX_ATIME != 0 && failureMask&linux.STATX_ATIME == 0 {
		d.inode.atime.Store(stat.Atime.ToNsec())
		d.inode.atimeDirty.Store(0)
	}
	if stat.Mask&linux.STATX_MTIME != 0 && failureMask&linux.STATX_MTIME == 0 {
		d.inode.mtime.Store(stat.Mtime.ToNsec())
		d.inode.mtimeDirty.Store(0)
	}
	d.inode.ctime.Store(now)
	if failureMask != 0 || (d.inode.backendFile() != nil && failureErr != nil) {
		// Setting some attribute failed on the remote filesystem.
		return failureErr
	}
	return nil
}

// doAllocate performs an allocate operation on d. Note that d.inode.metadataMu will
// be held when allocate is called.
func (d *dentry) checkPermissions(creds *auth.Credentials, ats vfs.AccessTypes) error {
	return vfs.GenericCheckPermissions(creds, ats, linux.FileMode(d.inode.mode.Load()), nil, auth.KUID(d.inode.uid.Load()), auth.KGID(d.inode.gid.Load()))
}

// Preconditions: d.inode.metadataMu must be locked.
func (d *dentry) checkXattrPermissions(creds *auth.Credentials, name string, ats vfs.AccessTypes) error {
	// Deny access to the "system" namespaces since applications may expect these
	// to affect kernel behavior in unimplemented ways (b/148380782).
	if strings.HasPrefix(name, linux.XATTR_SYSTEM_PREFIX) {
		return linuxerr.EOPNOTSUPP
	}
	// Disallow the "trusted" namespace because neither appfs nor the sentry
	// processes have the capability to set these. It requires CAP_SYS_ADMIN in
	// the host's root user namespace.
	if d.inode.backendFile() == nil && strings.HasPrefix(name, linux.XATTR_TRUSTED_PREFIX) {
		return linuxerr.EOPNOTSUPP
	}
	// Do not allow writes to the "security" namespace on the host filesystem.
	if d.inode.backendFile() == nil && ats.MayWrite() && strings.HasPrefix(name, linux.XATTR_SECURITY_PREFIX) {
		return linuxerr.EOPNOTSUPP
	}
	// Allow all other extended attributes to be passed through to remote.
	mode := linux.FileMode(d.inode.mode.RacyLoad())
	kuid := auth.KUID(d.inode.uid.RacyLoad())
	kgid := auth.KGID(d.inode.gid.RacyLoad())
	if err := vfs.GenericCheckPermissions(creds, ats, mode, nil, kuid, kgid); err != nil {
		return err
	}
	return vfs.CheckXattrPermissions(creds, ats, mode, kuid, name)
}

func (d *dentry) mayDelete(creds *auth.Credentials, child *dentry) error {
	return vfs.CheckDeleteSticky(
		creds,
		linux.FileMode(d.inode.mode.Load()),
		auth.KUID(d.inode.uid.Load()),
		auth.KUID(child.inode.uid.Load()),
		auth.KGID(child.inode.gid.Load()),
	)
}
