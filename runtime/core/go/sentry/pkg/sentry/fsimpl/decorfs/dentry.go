//go:build linux || android

package decorfs

import (
	"fmt"
	"sync/atomic"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/refs"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/sync"
)

// dentry implements vfs.DentryImpl.
//
// +stateify savable
type dentry struct {
	memmap.MappableNoHugepages

	vfsd vfs.Dentry

	// refs is the reference count. Each dentry holds a reference on its
	// parent, even if disowned. An additional reference is held on all
	// synthetic dentries, and all dentries for which endpoint is non-nil,
	// until they are unlinked or invalidated. (Only a single additional
	// reference is held on synthetic dentries that also have endpoint != nil.)
	// When refs reaches 0, the dentry may be added to the cache or destroyed.
	// If refs == -1, the dentry has already been destroyed. refs is accessed
	// using atomic memory operations.
	refs atomicbitops.Int64

	// parent is this dentry's parent directory. Each dentry holds a reference
	// on its parent. If this dentry is a filesystem root, parent is nil.
	// parent is protected by filesystem.renameMu.
	parent atomic.Pointer[dentry] `state:".(*dentry)"`

	// name is the name of this dentry in its parent. If this dentry is a
	// filesystem root, name is the empty string. name is protected by
	// filesystem.renameMu.
	name string

	// inode is the inode represented by this dentry. Multiple Dentries may
	// share a single non-directory inode (with hard links). inode is
	// immutable.
	inode *inode

	// If deleted is non-zero, the file represented by this dentry has been
	// deleted. It is accessed using atomic memory operations.
	deleted atomicbitops.Uint32

	// cachingMu is used to synchronize concurrent dentry caching attempts on
	// this dentry.
	cachingMu sync.Mutex `state:"nosave"`

	// If cached is true, this dentry is part of filesystem.dentryCache. cached
	// is protected by cachingMu.
	cached bool

	// cacheEntry links dentry into filesystem.dentryCache.dentries. It is
	// protected by filesystem.dentryCache.mu.
	cacheEntry dentryListElem

	// syncableListEntry links dentry into filesystem.syncableDentries. It is
	// protected by filesystem.syncMu.
	syncableListEntry dentryListElem

	// opMu synchronizes operations on this dentry. Operations that mutate
	// the dentry tree must hold this lock for writing. Operations that
	// only read the tree must hold for reading.
	opMu sync.RWMutex `state:"nosave"`

	// childrenMu protects the cached children data for this dentry.
	childrenMu sync.Mutex `state:"nosave"`

	// children contains cached child dentries; in Exclusive mode a nil value
	// caches a negative lookup (ENOENT).
	//
	// +checklocks:childrenMu
	children map[string]*dentry

	// negChildren counts nil (negative) entries currently in children.
	//
	// +checklocks:childrenMu
	negChildren int `state:"nosave"`

	// If this dentry represents a directory, syntheticChildren is the number
	// of child dentries for which dentry.isSynthetic() == true.
	//
	// +checklocks:childrenMu
	syntheticChildren int

	// If this dentry represents a directory and dirents is not nil (synthetic
	// or Exclusive directories), then dirents is a cache of all entries in the
	// directory. childrenSet stores the `Name` field of all dirents for O(1)
	// negative checks. dirents and childrenSet share the same lifecycle.
	//
	// +checklocks:childrenMu
	dirents []vfs.Dirent `state:"nosave"`
	// +checklocks:childrenMu
	childrenSet map[string]struct{} `state:"nosave"`

	// forMountpoint marks directories that were created for mount points during
	// container startup. This is used during restore, in case these mount points
	// need to be recreated.
	forMountpoint bool
}

// +stateify savable
type dentryListElem struct {
	// d is the dentry that this elem represents.
	d *dentry
	dentryEntry
}

func (fs *filesystem) inoFromKey(key inoKey) uint64 {
	fs.inoMu.Lock()
	defer fs.inoMu.Unlock()

	if ino, ok := fs.inoByKey[key]; ok {
		return ino
	}
	ino := fs.nextIno()
	fs.inoByKey[key] = ino
	return ino
}

func (fs *filesystem) nextIno() uint64 {
	return fs.lastIno.Add(1)
}

// init must be called before first use of d.
func (d *dentry) init() {
	d.cacheEntry.d = d
	d.syncableListEntry.d = d
	d.vfsd.Init(d)
	refs.Register(d)
}

// WriteCount implements vfs.WriteCounter.WriteCount.
func (d *dentry) WriteCount() *vfs.WriteCount {
	return &d.inode.writeCount
}

// Preconditions: !d.inode.isSynthetic().
// Preconditions: d.inode.metadataMu is locked.
// +checklocks:d.inode.metadataMu
func (d *dentry) IncRef() {
	// d.refs may be 0 if d.inode.fs.renameMu is locked, which serializes against
	// d.checkCachingLocked().
	r := d.refs.Add(1)
	if d.LogRefs() {
		refs.LogIncRef(d, r)
	}
}

// TryIncRef implements vfs.DentryImpl.TryIncRef.
func (d *dentry) TryIncRef() bool {
	for {
		r := d.refs.Load()
		if r <= 0 {
			return false
		}
		if d.refs.CompareAndSwap(r, r+1) {
			if d.LogRefs() {
				refs.LogTryIncRef(d, r+1)
			}
			return true
		}
	}
}

// DecRef implements vfs.DentryImpl.DecRef.
func (d *dentry) DecRef(ctx context.Context) {
	if d.decRefNoCaching() == 0 {
		d.checkCachingLocked(ctx, false /* renameMuWriteLocked */, false /* keepRenameMu */)
	}
}

// decRefNoCaching decrements d's reference count without calling
// d.checkCachingLocked, even if d's reference count reaches 0; callers are
// responsible for ensuring that d.checkCachingLocked will be called later.
func (d *dentry) decRefNoCaching() int64 {
	r := d.refs.Add(-1)
	if d.LogRefs() {
		refs.LogDecRef(d, r)
	}
	if r < 0 {
		panic("decorfs.dentry.decRefNoCaching() called without holding a reference")
	}
	return r
}

// RefType implements refs.CheckedObject.Type.
func (*dentry) RefType() string {
	return "decorfs.dentry"
}

// LeakMessage implements refs.CheckedObject.LeakMessage.
func (d *dentry) LeakMessage() string {
	return fmt.Sprintf("[decorfs.dentry %p] reference count of %d instead of -1", d, d.refs.Load())
}

// LogRefs implements refs.CheckedObject.LogRefs.
//
// This should only be set to true for debugging purposes, as it can generate an
// extremely large amount of output and drastically degrade performance.
func (*dentry) LogRefs() bool {
	return false
}

// InotifyWithParent implements vfs.DentryImpl.InotifyWithParent.
func (d *dentry) InotifyWithParent(ctx context.Context, events, cookie uint32, et vfs.EventType) {
	if d.isDir() {
		events |= linux.IN_ISDIR
	}

	d.inode.fs.ancestryMu.RLock()
	// The ordering below is important, Linux always notifies the parent first.
	if parent := d.parent.Load(); parent != nil {
		parent.inode.watches.Notify(ctx, d.name, events, cookie, et, d.isDeleted())
	}
	d.inode.watches.Notify(ctx, "", events, cookie, et, d.isDeleted())
	d.inode.fs.ancestryMu.RUnlock()
}

// Watches implements vfs.DentryImpl.Watches.
func (d *dentry) Watches() *vfs.Watches {
	return &d.inode.watches
}

// LandlockSlot implements vfs.DentryImpl.LandlockSlot.
func (d *dentry) LandlockSlot() vfs.LandlockSlot {
	return &d.inode.landlock
}

// contextID is this package's type for context.Context.Value keys.
type contextID int

const (
	// CtxCheckCachingList is a Context.Value key for a **[]*dentry. While
	// fs.renameMu is held, inotify notifications are sent with this key set so
	// that OnZeroWatches appends dentries to the list instead of checking them
	// under the caller's lock; the caller checks the list once it unlocks.
	CtxCheckCachingList contextID = iota
)

// withCheckCachingList returns ctx with CtxCheckCachingList set to ds.
//
// Preconditions: fs.renameMu must be locked.
func withCheckCachingList(ctx context.Context, ds **[]*dentry) context.Context {
	return context.WithValue(ctx, CtxCheckCachingList, ds)
}

// OnZeroWatches implements vfs.DentryImpl.OnZeroWatches.
//
// If no watches are left on this dentry and it has no references, cache it.
func (d *dentry) OnZeroWatches(ctx context.Context) {
	if ds, ok := ctx.Value(CtxCheckCachingList).(**[]*dentry); ok {
		*ds = appendDentry(*ds, d)
		return
	}
	d.checkCachingLocked(ctx, false /* renameMuWriteLocked */, false /* keepRenameMu */)
}

// checkCachingLocked should be called after d's reference count becomes 0 or
// it becomes disowned.
//
// For performance, checkCachingLocked can also be called after d's reference
// count becomes non-zero, so that d can be removed from the LRU cache. This
// may help in reducing the size of the cache and hence reduce evictions. Note
// that this is not necessary for correctness.
//
// It may be called on a destroyed dentry. For example,
// renameMu[R]UnlockAndCheckCaching may call checkCachingLocked multiple times
// for the same dentry when the dentry is visited more than once in the same
// operation. One of the calls may destroy the dentry, so subsequent calls will
// do nothing.
//
// Preconditions: d.inode.fs.renameMu must be locked for writing if
// renameMuWriteLocked is true; it may be temporarily unlocked unless keepRenameMu
// is true.
func (d *dentry) checkCachingLocked(ctx context.Context, renameMuWriteLocked, keepRenameMu bool) {
	d.cachingMu.Lock()
	refs := d.refs.Load()
	if refs == -1 {
		// Dentry has already been destroyed.
		d.cachingMu.Unlock()
		return
	}
	if refs > 0 {
		// fs.dentryCache.dentries is permitted to contain dentries with non-zero
		// refs, which are skipped by fs.evictCachedDentryLocked() upon reaching
		// the end of the LRU. But it is still beneficial to remove d from the
		// cache as we are already holding d.cachingMu. Keeping a cleaner cache
		// also reduces the number of evictions (which is expensive as it acquires
		// fs.renameMu).
		d.removeFromCacheLocked()
		d.cachingMu.Unlock()
		return
	}
	// Deleted and invalidated dentries with zero references are no longer
	// reachable by path resolution and should be dropped immediately.
	if d.vfsd.IsDead() {
		d.removeFromCacheLocked()
		d.cachingMu.Unlock()
		if !renameMuWriteLocked {
			// Need to lock d.inode.fs.renameMu for writing as needed by d.destroyLocked().
			d.inode.fs.renameMu.Lock()
			defer d.inode.fs.renameMu.Unlock()
			// Now that renameMu is locked for writing, no more refs can be taken on
			// d because path resolution requires renameMu for reading at least.
			if d.refs.Load() != 0 {
				// Destroy d only if its ref is still 0. If not, either someone took a
				// ref on it or it got destroyed before fs.renameMu could be acquired.
				return
			}
		}
		var ds *[]*dentry
		if d.isDeleted() {
			d.inode.watches.HandleDeletion(withCheckCachingList(ctx, &ds))
		}
		d.destroyLocked(ctx, keepRenameMu) // +checklocksforce: renameMu must be acquired at this point.
		if ds != nil {
			for _, td := range *ds {
				td.checkCachingLocked(ctx, true /* renameMuWriteLocked */, keepRenameMu) // +checklocksforce: renameMu must be acquired at this point.
			}
			putDentrySlice(ds)
		}
		return
	}
	if d.vfsd.IsEvictable() {
		d.cachingMu.Unlock()
		// Attempt to evict.
		if renameMuWriteLocked {
			d.evictLocked(ctx, keepRenameMu) // +checklocksforce: renameMu is locked in this case.
			return
		}
		d.evict(ctx)
		return
	}
	// If d still has inotify watches and it is not deleted or invalidated, it
	// can't be evicted. Otherwise, we will lose its watches, even if a new
	// dentry is created for the same file in the future. Note that the size of
	// d.inode.watches cannot concurrently transition from zero to non-zero, because
	// adding a watch requires holding a reference on d.
	if d.inode.watches.Size() > 0 {
		// As in the refs > 0 case, removing d is beneficial.
		d.removeFromCacheLocked()
		d.cachingMu.Unlock()
		return
	}

	if d.inode.fs.released.Load() != 0 {
		d.cachingMu.Unlock()
		if !renameMuWriteLocked {
			// Need to lock d.inode.fs.renameMu to access d.parent. Lock it for writing as
			// needed by d.destroyLocked() later.
			d.inode.fs.renameMu.Lock()
			defer d.inode.fs.renameMu.Unlock()
		}
		if parent := d.parent.Load(); parent != nil {
			parent.childrenMu.Lock()
			delete(parent.children, d.name)
			parent.childrenMu.Unlock()
		}
		d.destroyLocked(ctx, keepRenameMu) // +checklocksforce: see above.
		return
	}

	d.inode.fs.dentryCache.mu.Lock()
	// If d is already cached, just move it to the front of the LRU.
	if d.cached {
		d.inode.fs.dentryCache.dentries.Remove(&d.cacheEntry)
		d.inode.fs.dentryCache.dentries.PushFront(&d.cacheEntry)
		d.inode.fs.dentryCache.mu.Unlock()
		d.cachingMu.Unlock()
		return
	}
	// Cache the dentry, then evict the least recently used cached dentry if
	// the cache becomes over-full.
	d.inode.fs.dentryCache.dentries.PushFront(&d.cacheEntry)
	d.inode.fs.dentryCache.dentriesLen++
	d.cached = true
	shouldEvict := d.inode.fs.dentryCache.dentriesLen > d.inode.fs.dentryCache.maxCachedDentries
	d.inode.fs.dentryCache.mu.Unlock()
	d.cachingMu.Unlock()

	if shouldEvict {
		if !renameMuWriteLocked {
			// Need to lock d.inode.fs.renameMu for writing as needed by
			// d.evictCachedDentryLocked().
			d.inode.fs.renameMu.Lock()
			defer d.inode.fs.renameMu.Unlock()
		}
		d.inode.fs.evictCachedDentryLocked(ctx, keepRenameMu) // +checklocksforce: see above.
	}
}

// Preconditions: d.cachingMu must be locked.
func (d *dentry) removeFromCacheLocked() {
	if d.cached {
		d.inode.fs.dentryCache.mu.Lock()
		d.inode.fs.dentryCache.dentries.Remove(&d.cacheEntry)
		d.inode.fs.dentryCache.dentriesLen--
		d.inode.fs.dentryCache.mu.Unlock()
		d.cached = false
	}
}

// Precondition: fs.renameMu must be locked for writing; it may be temporarily
// unlocked unless keepRenameMu is true.
// +checklocks:fs.renameMu
func (fs *filesystem) evictAllCachedDentriesLocked(ctx context.Context, keepRenameMu bool) {
	for fs.evictCachedDentryLocked(ctx, keepRenameMu) {
	}
}

// Preconditions:
//   - fs.renameMu must be locked for writing; it may be temporarily unlocked
//     unless keepRenameMu is true.
//
// +checklocks:fs.renameMu
func (fs *filesystem) evictCachedDentryLocked(ctx context.Context, keepRenameMu bool) bool {
	fs.dentryCache.mu.Lock()
	victim := fs.dentryCache.dentries.Back()
	fs.dentryCache.mu.Unlock()
	if victim == nil {
		// fs.dentryCache.dentries may have become empty between when it was
		// checked and when we locked fs.dentryCache.mu.
		return false
	}
	// Each filesystem owns its cache, so the victim is always fs's.
	victim.d.evictLocked(ctx, keepRenameMu) // +checklocksforce: owned as precondition.
	return true
}

// Preconditions:
//   - d.inode.fs.renameMu must not be locked for writing.
func (d *dentry) evict(ctx context.Context) {
	d.inode.fs.renameMu.Lock()
	defer d.inode.fs.renameMu.Unlock()
	d.evictLocked(ctx, false /* keepRenameMu */)
}

// Preconditions:
//   - d.inode.fs.renameMu must be locked for writing; it may be temporarily
//     unlocked unless keepRenameMu is true.
//
// +checklocks:d.inode.fs.renameMu
func (d *dentry) evictLocked(ctx context.Context, keepRenameMu bool) {
	d.cachingMu.Lock()
	d.removeFromCacheLocked()
	// d.refs or d.inode.watches.Size() may have become non-zero from an earlier path
	// resolution since it was inserted into fs.dentryCache.dentries.
	if d.refs.Load() != 0 || d.inode.watches.Size() != 0 {
		d.cachingMu.Unlock()
		return
	}
	if parent := d.parent.Load(); parent != nil {
		parent.opMu.Lock()
		if !d.vfsd.IsDead() {
			// Note that d can't be a mount point (in any mount namespace), since VFS
			// holds references on mount points.
			rcs := d.inode.fs.vfsfs.VirtualFilesystem().InvalidateDentry(ctx, &d.vfsd)
			for _, rc := range rcs {
				rc.DecRef(ctx)
			}

			parent.childrenMu.Lock()
			delete(parent.children, d.name)
			parent.childrenMu.Unlock()

			// We're only deleting the dentry, not the file it
			// represents, so we don't need to update
			// victim parent.dirents etc.
		}
		parent.opMu.Unlock()
	}
	// Safe to unlock cachingMu now that d.vfsd.IsDead(). Henceforth any
	// concurrent caching attempts on d will attempt to destroy it and so will
	// try to acquire fs.renameMu (which we have already acquiredd). Hence,
	// fs.renameMu will synchronize the destroy attempts.
	d.cachingMu.Unlock()
	d.destroyLocked(ctx, keepRenameMu) // +checklocksforce: owned as precondition.
}

// destroyDisconnected destroys an uncached, unparented dentry. There are no
// locking preconditions.
func (d *dentry) destroyDisconnected(ctx context.Context, destroyInode bool) {
	if destroyInode {
		d.inode.destroy(ctx, d)
	}
	if !d.inode.isSynthetic() {
		// Remove d from the set of syncable dentries.
		d.inode.fs.syncMu.Lock()
		d.inode.fs.syncableDentries.Remove(&d.syncableListEntry)
		d.inode.fs.syncMu.Unlock()
	}

	// Drop references and stop tracking this child.
	d.refs.Store(-1)
	refs.Unregister(d)
}

// destroyLocked destroys the dentry.
//
// Preconditions:
//   - d.inode.fs.renameMu must be locked for writing; it may be temporarily
//     unlocked unless keepRenameMu is true.
//   - d.refs == 0.
//   - d.parent.children[d.name] != d, i.e. d is not reachable by path traversal
//     from its former parent dentry.
//
// +checklocks:d.inode.fs.renameMu
func (d *dentry) destroyLocked(ctx context.Context, keepRenameMu bool) {
	switch d.refs.Load() {
	case 0:
		// Mark the dentry destroyed.
		d.refs.Store(-1)
	case -1:
		panic("dentry.destroyLocked() called on already destroyed dentry")
	default:
		panic("dentry.destroyLocked() called with references on the dentry")
	}

	destroyInode := false
	// Remove the inode from the inode map.
	d.inode.fs.inodeMu.Lock()
	d.inode.refs.DecRef(func() {
		destroyInode = true
		if !d.isDir() {
			// Only non-directory inodes are cached in inodeByKey.
			delete(d.inode.fs.inodeByKey, d.inode.inoKey)
		}
	})
	d.inode.fs.inodeMu.Unlock()

	if keepRenameMu {
		d.destroyDisconnected(ctx, destroyInode)
	} else {
		// Allow the following to proceed without renameMu locked to improve
		// scalability.
		d.inode.fs.renameMu.Unlock()
		d.destroyDisconnected(ctx, destroyInode)
		d.inode.fs.renameMu.Lock()
	}

	// Drop the reference held by d on its parent without recursively locking
	// d.inode.fs.renameMu.

	if parent := d.parent.Load(); parent != nil && parent.decRefNoCaching() == 0 {
		parent.checkCachingLocked(ctx, true /* renameMuWriteLocked */, keepRenameMu)
	}
}

func (d *dentry) isDeleted() bool {
	return d.deleted.Load() != 0
}

func (d *dentry) setDeleted() {
	d.deleted.Store(1)
}
