//go:build linux || android

package decorfs

import (
	"strings"

	hostdecorfs "github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/statx"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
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

	// Host file size, kept up to date for O_APPEND writes and protected by
	// metadataMu (atomic loads are used for lockless readers).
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

	//	- If this inode represents a regular file or directory, readFD (if not
	//    -1) is a host FD used for reads and host-backed memory mappings.
	//
	//	- If this inode represents a regular file, writeFD (if not -1) is a host
	//    FD used for writes by all regularFileFDs representing this inode.
	//
	// These fields are protected by handleMu. readFD and writeFD are
	// additionally written using atomic memory operations, allowing them to be
	// read with atomic loads without locking handleMu.
	//
	// readFD and writeFD may or may not be the same file descriptor. Once either
	// transitions from closed (-1) to open, it may be mutated with handleMu
	// locked, but cannot be closed until the inode is destroyed.
	handleMu sync.RWMutex       `state:"nosave"`
	readFD   atomicbitops.Int32 `state:"nosave"`
	writeFD  atomicbitops.Int32 `state:"nosave"`

	// mmapFile implements memmap.File backed by readFD.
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

	// refs is the reference count of the inode. A dentry holds a reference on
	// the inode it points to. refs is protected by fs.inodeMu.
	refs int64

	// file is the pinned host inode handle for non-synthetic inodes. Host FDs
	// are reopened by name from the parent during restore.
	file *hostdecorfs.HostFile `state:"nosave"`

	// synthetic distinguishes synthetic directories, sockets, and pipes from
	// host-backed inodes across closeHostFDs and checkpoint/restore.
	synthetic bool
}

// newHostDentry creates a new dentry representing file, reusing a cached inode
// for non-directory hard links when present. Consumes file.
func (fs *filesystem) newHostDentry(file *hostdecorfs.HostFile) (*dentry, error) {
	var stat unix.Statx_t
	hasXattrs, epoch, err := file.StatWithHint(file.FD(), &stat)
	if err != nil {
		log.Warningf("failed to stat FD %d: %v", file.FD(), err)
		file.Close()
		return nil, err
	}
	if err := checkSupportedFileType(uint32(stat.Mode)); err != nil {
		log.Warningf("checkSupportedFileType() failed for FD %d with mode %#o: %v", file.FD(), stat.Mode, err)
		file.Close()
		return nil, err
	}
	isDir := uint32(stat.Mode)&linux.FileTypeMask == linux.ModeDirectory
	inoKey := inoKeyFromUnixStatx(&stat)

	// Allocate the dentry and its inode together in the common non-hardlink case.
	temp := struct {
		d dentry
		i inode
	}{}
	// Force new inode creation for directory inodes to avoid hard-linking directories
	// or aliasing bind-mounted directories that report the same host (dev, ino).
	temp.d.inode = fs.getOrCreateInode(inoKey, isDir, /* dontCache */
		file.Close,
		func() *inode { return temp.i.initHost(fs, file, &stat, inoKey, hasXattrs, epoch) })

	temp.d.init()
	// Hold the extra existence reference for dentries adopting an existing
	// bound-socket endpoint.
	if temp.d.inode.endpoint != nil {
		temp.d.IncRef()
	}
	fs.syncMu.Lock()
	fs.syncableDentries.pushBack(&temp.d)
	fs.syncMu.Unlock()
	return &temp.d, nil
}

// initHost runs before the inode is published.
func (i *inode) initHost(fs *filesystem, file *hostdecorfs.HostFile, stat *unix.Statx_t, key inoKey, hasXattrs bool, epoch uint32) *inode {
	*i = inode{
		fs:           fs,
		inoKey:       key,
		ino:          fs.inoFromKey(key),
		rdevMajor:    stat.Rdev_major,
		rdevMinor:    stat.Rdev_minor,
		mode:         atomicbitops.FromUint32(uint32(stat.Mode)),
		uid:          atomicbitops.FromUint32(stat.Uid),
		gid:          atomicbitops.FromUint32(stat.Gid),
		blockSize:    atomicbitops.FromUint32(uint32(hostarch.PageSize)),
		attrEpoch:    atomicbitops.FromUint32(epoch),
		xattrsLoaded: !hasXattrs,
	}
	i.init(file, false /* synthetic */)
	if stat.Mask&linux.STATX_SIZE != 0 {
		i.size = atomicbitops.FromUint64(stat.Size)
	}
	if stat.Blksize != 0 {
		i.blockSize = atomicbitops.FromUint32(stat.Blksize)
	}
	if stat.Mask&linux.STATX_ATIME != 0 {
		i.atime = atomicbitops.FromInt64(dentryTimestamp(stat.Atime))
	} else {
		i.atime = atomicbitops.FromInt64(fs.clock.Now().Nanoseconds())
	}
	if stat.Mask&linux.STATX_MTIME != 0 {
		i.mtime = atomicbitops.FromInt64(dentryTimestamp(stat.Mtime))
	} else {
		i.mtime = atomicbitops.FromInt64(fs.clock.Now().Nanoseconds())
	}
	if stat.Mask&linux.STATX_CTIME != 0 {
		i.ctime = atomicbitops.FromInt64(dentryTimestamp(stat.Ctime))
	} else {
		i.ctime = atomicbitops.FromInt64(i.mtime.Load())
	}
	if stat.Mask&linux.STATX_BTIME != 0 {
		i.btime = atomicbitops.FromInt64(dentryTimestamp(stat.Btime))
		i.btimeValid = atomicbitops.FromBool(true)
	}
	switch {
	case stat.Mask&linux.STATX_NLINK != 0:
		i.nlink = atomicbitops.FromUint32(stat.Nlink)
	case i.fileType() == linux.ModeDirectory:
		i.nlink = atomicbitops.FromUint32(2)
	default:
		i.nlink = atomicbitops.FromUint32(1)
	}
	return i
}

func checkSupportedFileType(mode uint32) error {
	switch mode & unix.S_IFMT {
	case unix.S_IFREG, unix.S_IFDIR, unix.S_IFLNK, unix.S_IFCHR, unix.S_IFSOCK, unix.S_IFIFO:
		return nil
	default:
		return unix.EPERM
	}
}

func (i *inode) init(file *hostdecorfs.HostFile, synthetic bool) {
	i.refs = 1
	i.readFD = atomicbitops.FromInt32(-1)
	i.writeFD = atomicbitops.FromInt32(-1)
	i.mmapFile.SetFD(-1)
	i.file = file
	i.synthetic = synthetic
}

func (i *inode) isSynthetic() bool {
	return i.synthetic
}

func (i *inode) destroy() {
	i.handleMu.Lock()
	i.closeHostFDs()
	i.handleMu.Unlock()
}

func (d *dentry) refreshSizeLocked(_ context.Context) error {
	d.inode.handleMu.RLock()

	// Can use RacyLoad() because handleMu is locked.
	if d.inode.writeFD.RacyLoad() < 0 {
		d.inode.handleMu.RUnlock()
		// Use a suitable FD if we don't have a writable host FD.
		return d.inode.updateMetadataLocked(-1)
	}

	// Using statx(2) with a minimal mask is faster than fstat(2).
	var stat unix.Statx_t
	// Can use RacyLoad() because handleMu is locked.
	err := statx.Statx(int(d.inode.writeFD.RacyLoad()), "", unix.AT_EMPTY_PATH, unix.STATX_SIZE, &stat)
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
	return i.attrEpoch.Load() != i.file.AttrEpoch()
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
	return i.updateMetadataLocked(-1)
}

// Preconditions: !i.isSynthetic().
func (i *inode) updateMetadata(_ context.Context) error {
	// i.metadataMu must be locked *before* we stat so that we do not end up
	// updating stale attributes in i.updateMetadataFromStatxLocked().
	i.metadataMu.Lock()
	defer i.metadataMu.Unlock()
	return i.updateMetadataLocked(-1)
}

func (i *inode) isSymlink() bool {
	return i.fileType() == linux.S_IFLNK
}

func (i *inode) readlink() (string, error) {
	return i.file.Readlink()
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
	return vfs.GenericCheckPermissions(creds, ats, linux.FileMode(d.inode.mode.Load()), nil, auth.KUID(d.inode.uid.Load()), auth.KGID(d.inode.gid.Load()))
}

// Preconditions:
//   - !d.inode.isSynthetic().
//   - d.inode.metadataMu must be locked.
func (d *dentry) checkXattrPermissions(creds *auth.Credentials, name string, ats vfs.AccessTypes) error {
	// Deny access to the "system" namespaces since applications may expect these
	// to affect kernel behavior in unimplemented ways (b/148380782).
	if strings.HasPrefix(name, linux.XATTR_SYSTEM_PREFIX) {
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
