//go:build linux || android

package decorfs

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/refs"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/sync"
	"gvisor.dev/gvisor/runsc/config"
)

const Name = "decorfs"

const (
	defaultMaxCachedDentries   = 1000
	exclusiveMaxCachedDentries = 2048
	maxNegChildrenPerDir       = 1024
)

// +stateify savable
type dentryCache struct {
	// maxCachedDentries is the maximum number of cacheable dentries.
	// maxCachedDentries is immutable.
	maxCachedDentries uint64
	// mu protects the below fields.
	mu sync.Mutex `state:"nosave"`
	// dentries contains all dentries with 0 references. Due to race conditions,
	// it may also contain dentries with non-zero references.
	dentries dentryList
	// dentriesLen is the number of dentries in dentries.
	dentriesLen uint64
}

// FilesystemType constructs decorfs mounts and owns their shared host state.
// FilesystemType implements vfs.FilesystemType. The host state is a process
// resource; a restore opens it again (see WithRestore).
//
// +stateify savable
type FilesystemType struct {
	host      *Host            `state:"nosave"`
	resources assets.Resources `state:"nosave"`

	// dataDir is the App's data directory on the host. Source-namespace paths
	// are derived from it.
	dataDir         string
	sourceNamespace *vfs.MountNamespace
}

// filesystem implements vfs.FilesystemImpl.
//
// +stateify savable
type filesystem struct {
	vfsfs vfs.Filesystem

	// mf is used to allocate memory that caches regular file contents. mf is
	// immutable.
	mf *pgalloc.MemoryFile `state:"nosave"`

	// Host special-file policies are immutable.
	hostUDS  config.HostUDS
	hostFIFO config.HostFifo

	// source, readonly and exclusive locate and configure the pinned host root;
	// a restore resolves them again. All are immutable.
	source        string
	readonly      bool
	exclusive     bool
	resourceMount bool

	// clock is a realtime clock used to set timestamps in file operations.
	clock ktime.Clock

	// devMinor is the filesystem's minor device number. devMinor is immutable.
	devMinor uint32

	// root is the root dentry. root is immutable.
	root *dentry

	// renameMu serves two purposes:
	//
	//	- It synchronizes path resolution with renaming initiated by this
	//		client.
	//
	//	- It is held by path resolution to ensure that reachable dentries remain
	//		valid. A dentry is reachable by path resolution if it has a non-zero
	//		reference count (such that it is usable as vfs.ResolvingPath.Start() or
	//		is reachable from its children), or if it is a child dentry (such that
	//		it is reachable from its parent).
	renameMu sync.RWMutex `state:"nosave"`

	// ancestryMu additionally protects dentry.parent and dentry.name as
	// required by genericfstree.
	ancestryMu sync.RWMutex `state:"nosave"`

	dentryCache *dentryCache

	// syncableDentries contains all non-synthetic dentries. specialFileFDs
	// contains all open specialFileFDs. These fields are protected by syncMu.
	syncMu           sync.Mutex `state:"nosave"`
	syncableDentries dentryList
	specialFileFDs   specialFDList

	// inoByKey maps previously-observed device ID and host inode numbers to
	// internal inode numbers assigned to those files. inoByKey is not preserved
	// across checkpoint/restore because inode numbers may be reused between
	// different decorfs instances, so inode numbers may be repeated for different
	// files across checkpoint/restore. inoByKey is protected by inoMu.
	inoMu    sync.Mutex        `state:"nosave"`
	inoByKey map[inoKey]uint64 `state:"nosave"`
	// inodeByKey maps inoKey to non-directory inodes. inodeByKey is protected by
	// inodeMu. inodeByKey is similar to inoByKey, except that is not an
	// ever-growing map. This is to allow for the sharing of inodes across
	// dentries. As non-directory dentries are destroyed, their associated inode
	// entry in this map is cleared.
	inodeMu    sync.Mutex        `state:"nosave"`
	inodeByKey map[inoKey]*inode `state:"nosave"`

	// lastIno is the last inode number assigned to a file. lastIno is accessed
	// using atomic memory operations.
	lastIno atomicbitops.Uint64

	// savedDentryRW records open read/write handles during save/restore.
	savedDentryRW map[*dentry]savedDentryRW

	// savedDeletedOpenDentries records deleted dentries that are saved during
	// save/restore. These are still accessible via open application FDs.
	savedDeletedOpenDentries map[*dentry]struct{}

	// released is nonzero once filesystem.Release has been called.
	released atomicbitops.Int32
}

// getOrCreateInode returns an inode for the given inoKey, to avoid creating
// multiple inodes objects for the same inoKey. This is useful for sharing
// inodes across dentries.
//
// If a miss, `createInode` is called and the result is cached. If a hit,
// `onCacheHit` is called. This path locks fs.inodeMu.
//
// The caller is responsible for decrementing the inode's reference count when done.
func (fs *filesystem) getOrCreateInode(inoKey inoKey, dontCache bool, onCacheHit func(), createInode func() *inode) *inode {
	if dontCache {
		// Create a new inode and return it bypassing the cache. This is used for
		// creating inodes that are not meant to be shared across dentries.
		return createInode()
	}
	fs.inodeMu.Lock()
	defer fs.inodeMu.Unlock()
	if cachedInode, ok := fs.inodeByKey[inoKey]; ok {
		onCacheHit()
		cachedInode.incRef()
		return cachedInode
	}
	inode := createInode()
	fs.inodeByKey[inoKey] = inode
	return inode
}

// DrainDentryCache implements vfs.FilesystemImpl.DrainDentryCache.
func (fs *filesystem) DrainDentryCache(ctx context.Context) error {
	fs.renameMu.Lock()
	defer fs.renameMu.Unlock()
	fs.evictAllCachedDentriesLocked(ctx, true /* keepRenameMu */)
	return nil
}

// Release implements vfs.FilesystemImpl.Release.
func (fs *filesystem) Release(ctx context.Context) {
	fs.released.Store(1)

	mf := fs.mf
	fs.syncMu.Lock()
	for elem := fs.syncableDentries.Front(); elem != nil; elem = elem.Next() {
		d := elem.d
		d.inode.handleMu.Lock()
		d.inode.dataMu.Lock()
		if d.inode.isWriteHandleOk() {
			// Write dirty mapping data to the host file.
			h := d.inode.writeHandle()
			if err := fsutil.SyncDirtyAll(ctx, &d.inode.cache, &d.inode.dirty, d.inode.size.Load(), mf, h.writeFromBlocksAt); err != nil {
				log.Warningf("decorfs.filesystem.Release: failed to flush dentry: %v", err)
			}
			// TODO(jamieliu): Do we need to flushf/fsync d?
		}
		// Discard cached pages.
		d.inode.cache.DropAll(mf)
		d.inode.dirty.RemoveAllAndAccount()
		d.inode.dataMu.Unlock()
		// Close host FDs if they exist.
		d.inode.closeHostFDs()
		d.inode.handleMu.Unlock()
	}
	// There can't be any specialFileFDs still using fs, since each such
	// FileDescription would hold a reference on a Mount holding a reference on
	// fs.
	fs.syncMu.Unlock()

	// If leak checking is enabled, release all outstanding references in the
	// filesystem. We deliberately avoid doing this outside of leak checking; we
	// have released all external resources above rather than relying on dentry
	// destructors. fs.root may be nil if creating the client or initializing the
	// root dentry failed in GetFilesystem.
	if fs.root != nil && (fs.resourceMount || refs.GetLeakMode() != refs.NoLeakChecking) {
		fs.renameMu.Lock()
		fs.root.releaseExtraRefsRecursiveLocked(ctx)
		fs.evictAllCachedDentriesLocked(ctx, false /* keepRenameMu */)
		fs.renameMu.Unlock()

		// An extra reference was held by the filesystem on the root to prevent it from
		// being cached/evicted.
		fs.root.DecRef(ctx)
	}

	fs.vfsfs.VirtualFilesystem().PutAnonBlockDevMinor(fs.devMinor)
}

// releaseExtraRefsRecursiveLocked traverses the tree with root d and
// decrements the reference count on every synthetic dentry and dentry with
// endpoint != nil. Such dentries have one reference for existence that should
// be dropped during filesystem.Release.
//
// Precondition: d.inode.fs.renameMu is locked for writing.
func (d *dentry) releaseExtraRefsRecursiveLocked(ctx context.Context) {
	if d.inode.isSynthetic() || d.inode.endpoint != nil {
		d.decRefNoCaching()
		d.checkCachingLocked(ctx, true /* renameMuWriteLocked */, false /* keepRenameMu */)
	}
	if d.isDir() {
		var children []*dentry
		d.childrenMu.Lock()
		for _, child := range d.children {
			if child != nil {
				children = append(children, child)
			}
		}
		d.childrenMu.Unlock()
		for _, child := range children {
			if child != nil {
				child.releaseExtraRefsRecursiveLocked(ctx)
			}
		}
	}
}

// inoKey is the key used to identify the inode backing the dentry.
// +stateify savable
type inoKey struct {
	ino      uint64
	devMinor uint32
	devMajor uint32
}

func inoKeyFromUnixStatx(stat *unix.Statx_t) inoKey {
	return inoKey{
		ino:      stat.Ino,
		devMinor: stat.Dev_minor,
		devMajor: stat.Dev_major,
	}
}
