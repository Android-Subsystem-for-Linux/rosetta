//go:build linux || android

package decorfs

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

	// Host file size, which differs from other metadata in two ways:
	//
	//	- We make a best-effort attempt to keep it up to date even if
	//		!dentry.isSynthetic() for the sake of O_APPEND writes.
	//
	//	- size is protected by both metadataMu and dataMu (i.e. both must be
	//		locked to mutate it; locking either is sufficient to access it).
	size atomicbitops.Uint64
	// nlink counts the number of hard links to this inode. It's updated and
	// accessed using atomic operations. It's not protected by metadataMu like the
	// other metadata fields.
	nlink atomicbitops.Uint32

	// attrEpoch is the bucket's state.attrEpoch observed when cached metadata
	// and xattrs were last synchronized from the host.
	attrEpoch atomicbitops.Uint32 `state:"nosave"`

	// Cached host xattrs for Exclusive mounts; protected by metadataMu.
	xattrsLoaded bool              `state:"nosave"`
	xattrs       map[string]string `state:"nosave"`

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
	// same underlying file (see the decorfs filesystem section fo vfs/inotify.md for
	// a more in-depth discussion on this matter).
	watches vfs.Watches

	// landlock holds the Landlock object of this inode.
	landlock vfs.LandlockFileSlot

	// refs is the reference count of the inode. A dentry holds a reference on the inode
	// it points to. rsfs is protected by fs.inodeMu.
	refs inodeRefs

	// host distinguishes host-backed inodes from synthetic directories, sockets
	// and pipes. Its presence survives checkpoint while host descriptors do not.
	host *hostInode // immutable

	// resource names the immutable file to reopen in this Kernel's Resources.
	resource string

	// symlinkTarget holds the readlink target for a synthetic read-only symlink.
	symlinkTarget string
}

func (i *inode) init(host *hostInode) {
	i.refs.InitRefs()
	i.readFD = atomicbitops.FromInt32(-1)
	i.writeFD = atomicbitops.FromInt32(-1)
	i.mmapFD = atomicbitops.FromInt32(-1)
	i.mmapFile.SetFD(-1)
	i.host = host
}

// incRef increments the reference count on the inode. The ref count is used to determine
// whether the inode can be destroyed and removed from the inode cache.
func (i *inode) incRef() {
	i.refs.IncRef()
}

func (i *inode) isSynthetic() bool {
	return i.host == nil
}

func (i *inode) destroy(ctx context.Context, _ *dentry) {
	i.handleMu.Lock()
	defer i.handleMu.Unlock()
	i.dataMu.Lock()

	mf := i.fs.mf
	if i.isWriteHandleOk() {
		// Write dirty mapping pages back to the host file.
		h := i.writeHandle()
		if err := fsutil.SyncDirtyAll(ctx, &i.cache, &i.dirty, i.size.Load(), mf, h.writeFromBlocksAt); err != nil {
			log.Warningf("decorfs.dentry.destroyLocked: failed to write dirty data back: %v", err)
		}
	}
	// Discard cached data.
	if !i.cache.IsEmpty() {
		i.cache.DropAll(mf)
		i.dirty.RemoveAllAndAccount()
	}

	i.dataMu.Unlock()

	i.closeHostFDs()
}

func (d *dentry) refreshSizeLocked(_ context.Context) error {
	d.inode.handleMu.RLock()

	// Can use RacyLoad() because handleMu is locked.
	if d.inode.writeFD.RacyLoad() < 0 {
		d.inode.handleMu.RUnlock()
		// Use a suitable FD if we don't have a writable host FD.
		return d.inode.host.updateMetadataLocked(noHandle)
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

// needsHostRefresh reports whether cached host metadata or xattrs must be
// reloaded from the host. Exclusive mounts skip host statx unless another
// mount or process bumped the inode bucket's attrEpoch.
func (i *inode) needsHostRefresh() bool {
	if i.isSynthetic() {
		return false
	}
	if !i.fs.exclusive {
		return true
	}
	return i.attrEpoch.Load() != i.host.file.attrEpoch()
}

func (i *inode) refreshIfNeeded(ctx context.Context) error {
	if !i.needsHostRefresh() {
		return nil
	}
	return i.updateMetadata(ctx)
}

// +checklocks:i.metadataMu
func (i *inode) refreshIfNeededLocked() error {
	if !i.needsHostRefresh() {
		return nil
	}
	return i.host.updateMetadataLocked(noHandle)
}

// Preconditions: !i.isSynthetic().
func (i *inode) updateMetadata(_ context.Context) error {
	// d.inode.metadataMu must be locked *before* we stat so that we do not end up
	// updating stale attributes in d.updateMetadataFromStatxLocked().
	i.metadataMu.Lock()
	defer i.metadataMu.Unlock()
	return i.host.updateMetadataLocked(noHandle)
}

func (i *inode) isSymlink() bool {
	return i.fileType() == linux.S_IFLNK
}

func (i *inode) readlink() (string, error) {
	if i.isSynthetic() {
		return i.symlinkTarget, nil
	}
	return i.host.file.Readlink()
}

func (i *inode) fileType() uint32 {
	return i.mode.Load() & linux.S_IFMT
}

// landlockFileType returns i's file type for Landlock checks; see
// vfs.LandlockFileType.
func (i *inode) landlockFileType() linux.FileMode {
	return vfs.LandlockFileType(linux.FileMode(i.mode.Load()), i.rdevMajor, i.rdevMinor)
}

func (d *dentry) statTo(stat *linux.Statx) {
	stat.Mask = linux.STATX_TYPE | linux.STATX_MODE | linux.STATX_NLINK | linux.STATX_UID | linux.STATX_GID | linux.STATX_ATIME | linux.STATX_MTIME | linux.STATX_CTIME | linux.STATX_INO | linux.STATX_SIZE | linux.STATX_BLOCKS
	stat.Blksize = d.inode.blockSize.Load()
	stat.Nlink = d.inode.nlink.Load()
	stat.UID = d.inode.uid.Load()
	stat.GID = d.inode.gid.Load()
	stat.Mode = uint16(d.inode.mode.Load())
	stat.Ino = d.inode.ino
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

func (d *dentry) checkPermissions(creds *auth.Credentials, ats vfs.AccessTypes) error {
	if ats.MayWrite() && d.inode.fs.resourceMount {
		return linuxerr.EROFS
	}
	return vfs.GenericCheckPermissions(creds, ats, linux.FileMode(d.inode.mode.Load()), nil, auth.KUID(d.inode.uid.Load()), auth.KGID(d.inode.gid.Load()))
}

// Preconditions: d.inode.metadataMu must be locked.
func (d *dentry) checkXattrPermissions(creds *auth.Credentials, name string, ats vfs.AccessTypes) error {
	// Deny access to the "system" namespaces since applications may expect these
	// to affect kernel behavior in unimplemented ways (b/148380782).
	if strings.HasPrefix(name, linux.XATTR_SYSTEM_PREFIX) {
		return linuxerr.EOPNOTSUPP
	}
	// Synthetic nodes have no shared xattr store.
	if d.inode.hostFile() == nil && strings.HasPrefix(name, linux.XATTR_TRUSTED_PREFIX) {
		return linuxerr.EOPNOTSUPP
	}
	if d.inode.hostFile() == nil && ats.MayWrite() && strings.HasPrefix(name, linux.XATTR_SECURITY_PREFIX) {
		return linuxerr.EOPNOTSUPP
	}
	mode := linux.FileMode(d.inode.mode.RacyLoad())
	kuid := auth.KUID(d.inode.uid.RacyLoad())
	kgid := auth.KGID(d.inode.gid.RacyLoad())
	// Linux only skips the read permission check for reads of security.*,
	// system.*, and trusted.* xattrs, see fs/xattr.c:xattr_permission().
	if ats.MayWrite() || vfs.XattrReadNeedsFilePermission(name) {
		if err := vfs.GenericCheckPermissions(creds, ats, mode, nil, kuid, kgid); err != nil {
			return err
		}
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

func (i *inode) hostFile() *HostFile {
	if i.host != nil {
		return i.host.file
	}
	return nil
}
