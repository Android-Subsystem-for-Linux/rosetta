//go:build linux || android

// Package decorfs provides a native host-backed filesystem for the Sentry VFS.
//
// Real modes and data stay on the original host inode; only ownership,
// guest xattrs and emulated-link counts use the shared metadata tables.
package decorfs

import (
	"errors"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/hostcompat"
	"gvisor.dev/gvisor/pkg/log"
)

const bucketCount = 256

// bucket coordinates real inodes hashed to one persistent directory inode.
// The directory is also the backing-file directory; flock does not lock its
// children automatically. Each hostState opens its own file description.
type bucket struct {
	path    string
	file    *os.File
	openMu  sync.Mutex
	gate    sync.RWMutex
	readMu  sync.Mutex
	readers int
}

type nameRef struct {
	parent *hostFile
	name   string
	file   *hostFile // Original inode, including through an l2s name.
	entry  *hostFile // Actual directory entry, pinned until revalidation finishes.
}

func (n *nameRef) close() {
	if n.entry != nil && n.entry != n.file {
		n.entry.Close()
	}
	if n.file != nil {
		n.file.Close()
	}
	n.file, n.entry = nil, nil
}

func (n *nameRef) matches(other *nameRef) bool {
	if n.file == nil || other.file == nil {
		return n.file == nil && other.file == nil
	}
	return n.entry.id == other.entry.id && n.entry.fileType == other.entry.fileType &&
		n.file.id == other.file.id && n.file.fileType == other.file.fileType && n.file.alias == other.file.alias
}

func (b *bucket) open() error {
	b.openMu.Lock()
	defer b.openMu.Unlock()
	if b.file != nil {
		return nil
	}
	fd, err := unix.Open(b.path, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return err
	}
	b.file = os.NewFile(uintptr(fd), "decorfs-bucket")
	return nil
}

func (b *bucket) lock(write bool) error {
	if err := b.open(); err != nil {
		return err
	}
	if write {
		b.gate.Lock()
		if err := b.flock(unix.LOCK_EX); err != nil {
			b.gate.Unlock()
			return err
		}
		return nil
	}
	b.gate.RLock()
	b.readMu.Lock()
	defer b.readMu.Unlock()
	if b.readers == 0 {
		if err := b.flock(unix.LOCK_SH); err != nil {
			b.gate.RUnlock()
			return err
		}
	}
	b.readers++
	return nil
}

func (b *bucket) unlock(write bool) {
	if write {
		_ = b.flock(unix.LOCK_UN)
		b.gate.Unlock()
		return
	}
	b.readMu.Lock()
	b.readers--
	if b.readers == 0 {
		_ = b.flock(unix.LOCK_UN)
	}
	b.readMu.Unlock()
	b.gate.RUnlock()
}

func (b *bucket) flock(operation int) error {
	for {
		err := unix.Flock(int(b.file.Fd()), operation)
		if err != unix.EINTR {
			return err
		}
	}
}

// hostState owns metadata and inode coordination for all mounts in one Kernel.
// Persistent attributes and link groups span Kernels sharing the data directory.
type hostState struct {
	store    *store
	linkRoot string
	// linkParent is the host directory that contains linkRoot. Hiding the
	// private name by inode covers every alias without resolving FD paths.
	linkParent fileID
	hostUID    uint32
	hostGID    uint32
	lifetime   sync.RWMutex
	buckets    [bucketCount]bucket
	namespace  bucket
	onStep     func(string, *operation)
	closed     bool
	closeOnce  sync.Once
	closeError error
}

func openHostState(dataDir string, resources assets.Resources) (*hostState, error) {
	return (&hostState{}).open(dataDir, resources)
}

func (fs *hostState) open(dataDir string, resources assets.Resources) (*hostState, error) {
	if !filepath.IsAbs(dataDir) || resources == nil {
		return nil, unix.EINVAL
	}
	// Android may spell the same App directory as /data/user/0 or /data/data.
	// Native FD paths and private-path checks must use the same physical root.
	canonical, err := filepath.EvalSymlinks(dataDir)
	if err != nil {
		return nil, err
	}
	dataDir = canonical
	fs.linkRoot = filepath.Join(dataDir, "filesystem")
	fs.hostUID, fs.hostGID = uint32(os.Geteuid()), uint32(os.Getegid())
	fs.namespace.path = fs.linkRoot
	if err := os.MkdirAll(fs.linkRoot, 0o700); err != nil {
		return nil, err
	}
	entries, err := os.ReadDir(fs.linkRoot)
	if err != nil {
		return nil, err
	}
	directories := make(map[string]struct{}, len(entries))
	for _, entry := range entries {
		if entry.IsDir() {
			directories[entry.Name()] = struct{}{}
		}
	}
	// Bucket directories are never replaced: Sentries must lock the same
	// directory inode. One listing suffices to find the existing buckets.
	for i := range fs.buckets {
		name := bucketName(uint8(i))
		path := filepath.Join(fs.linkRoot, name)
		fs.buckets[i].path = path
		if _, exists := directories[name]; !exists {
			if err := os.MkdirAll(path, 0o700); err != nil {
				return nil, err
			}
		}
	}
	s, err := openStore(fs.linkRoot)
	if err != nil {
		return nil, err
	}
	fs.store = s
	var parent unix.Statx_t
	if err := hostcompat.Statx(unix.AT_FDCWD, filepath.Dir(fs.linkRoot), unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &parent); err != nil {
		_ = fs.store.close()
		return nil, err
	}
	fs.linkParent = fileID{unix.Mkdev(parent.Dev_major, parent.Dev_minor), parent.Ino}
	if _, err := fs.recover(nil); err != nil {
		log.Warningf("decorfs deferred recovery: %v", err)
	}
	return fs, nil
}

func (fs *hostState) Close() error {
	fs.closeOnce.Do(func() {
		// Every lock set holds a read lease, including while waiting for flock.
		// Closing cannot invalidate a lock carrier still used by an operation.
		fs.lifetime.Lock()
		defer fs.lifetime.Unlock()
		fs.closed = true
		for i := range fs.buckets {
			if f := fs.buckets[i].file; f != nil {
				fs.closeError = errors.Join(fs.closeError, f.Close())
			}
		}
		if fs.namespace.file != nil {
			fs.closeError = errors.Join(fs.closeError, fs.namespace.file.Close())
		}
		fs.closeError = errors.Join(fs.closeError, fs.store.flush())
		fs.closeError = errors.Join(fs.closeError, fs.store.close())
	})
	return fs.closeError
}

// importRoot imports an already pinned host FD without reopening its name.
func (fs *hostState) importRoot(fd int, readonly bool) (*hostFile, error) {
	f, err := fs.newFile(fd, readonly)
	if err != nil {
		return nil, err
	}
	unlock, err := fs.lockFiles(false, f)
	if err != nil {
		f.Close()
		return nil, err
	}
	unlock()
	return f, nil
}

func (fs *hostState) procPath(fd int) string {
	return "/proc/self/fd/" + strconv.Itoa(fd)
}

func (fs *hostState) private(path string) bool {
	path = filepath.Clean(path)
	return path == fs.linkRoot || strings.HasPrefix(path, fs.linkRoot+"/")
}

// ResolveMount pins the actual source before releasing namespace coordination.
// The returned reference is owned by the caller, including across path removal.
func (fs *hostState) ResolveMount(path string, readonly bool) (*hostFile, error) {
	fs.lifetime.RLock()
	defer fs.lifetime.RUnlock()
	if fs.closed {
		return nil, unix.EBADF
	}
	if !filepath.IsAbs(path) || fs.private(path) {
		return nil, unix.EACCES
	}
	if err := fs.namespace.lock(true); err != nil {
		return nil, err
	}
	defer fs.namespace.unlock(true)
	if _, err := fs.recoverLocked(nil); err != nil {
		return nil, err
	}
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return nil, err
	}
	var managed bool
	var managedBucket uint8
	if fs.private(resolved) {
		target, err := os.Readlink(path)
		if err != nil || filepath.Clean(target) != resolved {
			return nil, unix.EACCES
		}
		index, ok := fs.bodyIndex(resolved)
		if !ok {
			return nil, unix.EACCES
		}
		managed, managedBucket = true, index
	}
	file, err := fs.openRecoveryPath(resolved)
	if err != nil {
		return nil, err
	}
	if managed && file.id.bucket() != managedBucket {
		file.Close()
		return nil, unix.ESTALE
	}
	file.readonly = readonly
	return file, nil
}

// bodyIndex validates that path is a body inside the private tree and returns
// the bucket directory it lives in.
func (fs *hostState) bodyIndex(path string) (uint8, bool) {
	clean := filepath.Clean(path)
	dir := filepath.Dir(clean)
	name := filepath.Base(clean)
	if filepath.Dir(dir) != fs.linkRoot || len(name) != 32 {
		return 0, false
	}
	for _, character := range name {
		if !strings.ContainsRune("0123456789abcdef", character) {
			return 0, false
		}
	}
	index, err := strconv.Atoi(filepath.Base(dir))
	if err != nil || index < 0 || index >= bucketCount {
		return 0, false
	}
	return uint8(index), true
}

func (fs *hostState) body(row linkCount) string {
	return filepath.Join(fs.buckets[row.id.bucket()].path, row.object)
}

// failure preserves cleanup diagnostics while returning the concrete errno
// required by the VFS and host syscall error boundaries.
func (fs *hostState) failure(failures ...error) error {
	err := errors.Join(failures...)
	if err == nil {
		return nil
	}
	log.Warningf("decorfs operation or cleanup failed: %v", err)
	var errno unix.Errno
	if errors.As(err, &errno) {
		return errno
	}
	return unix.EIO
}

func (fs *hostState) step(point string, op *operation) {
	if fs.onStep != nil {
		fs.onStep(point, op)
	}
}

func (fs *hostState) lockFiles(write bool, files ...*hostFile) (func(), error) {
	return fs.lockSet(write, false, files...)
}

// lockSetNoDrain takes the same lease without looking at pending decisions.
func (fs *hostState) lockSetNoDrain(write, exclusive bool, files ...*hostFile) (func(), error) {
	var indices []uint8
	seen := make(map[fileID]struct{}, len(files))
	for _, f := range files {
		if _, duplicate := seen[f.id]; duplicate {
			continue
		}
		seen[f.id] = struct{}{}
		indices = append(indices, f.id.bucket())
	}
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return nil, unix.EBADF
	}
	if err := fs.namespace.lock(exclusive); err != nil {
		fs.lifetime.RUnlock()
		return nil, err
	}
	release, err := fs.acquireBuckets(write, indices...)
	if err != nil {
		fs.namespace.unlock(exclusive)
		fs.lifetime.RUnlock()
		return nil, err
	}
	return func() {
		release()
		fs.namespace.unlock(exclusive)
		fs.lifetime.RUnlock()
	}, nil
}

func (fs *hostState) lockSet(write, exclusive bool, files ...*hostFile) (func(), error) {
	var indices []uint8
	var ids []fileID
	seen := make(map[fileID]struct{}, len(files))
	for _, f := range files {
		if f.fs != fs {
			return nil, unix.EXDEV
		}
		if _, duplicate := seen[f.id]; duplicate {
			continue
		}
		seen[f.id] = struct{}{}
		indices = append(indices, f.id.bucket())
		ids = append(ids, f.id)
	}
	for {
		fs.lifetime.RLock()
		if fs.closed {
			fs.lifetime.RUnlock()
			return nil, unix.EBADF
		}
		if err := fs.namespace.lock(exclusive); err != nil {
			fs.lifetime.RUnlock()
			return nil, err
		}
		if exclusive {
			if _, err := fs.recoverLocked(nil, files...); err != nil {
				fs.namespace.unlock(exclusive)
				fs.lifetime.RUnlock()
				return nil, err
			}
		}
		release, err := fs.acquireBuckets(write, indices...)
		if err != nil {
			fs.namespace.unlock(exclusive)
			fs.lifetime.RUnlock()
			return nil, err
		}
		unlock := func() {
			release()
			fs.namespace.unlock(exclusive)
			fs.lifetime.RUnlock()
		}
		pending := false
		for _, index := range indices {
			if fs.store.pending(index) != 0 {
				pending = true
				break
			}
		}
		if !pending {
			return unlock, nil
		}
		unlock()
		retired, err := fs.recover(ids, files...)
		if err != nil {
			return nil, err
		}
		if retired == 0 {
			// The pending decision concerns another inode, or can only be
			// resolved through an FD we do not have. Making this access fail
			// would turn one stuck decision into an unusable bucket.
			return fs.lockSetNoDrain(write, exclusive, files...)
		}
	}
}

// lockBuckets takes the named buckets without the namespace barrier. Production
// write paths use lockBucket; the coordination tests need bucket contention in
// isolation.
func (fs *hostState) lockBuckets(write bool, indices ...uint8) (func(), error) {
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return nil, unix.EBADF
	}
	release, err := fs.acquireBuckets(write, indices...)
	if err != nil {
		fs.lifetime.RUnlock()
		return nil, err
	}
	return func() { release(); fs.lifetime.RUnlock() }, nil
}

// lockBucket takes the namespace barrier shared plus one bucket. Every write
// path needs the barrier: it is what keeps recovery from touching a live
// decision, and what keeps a staged node invisible between a create's phases.
func (fs *hostState) lockBucket(write bool, index uint8) (func(), error) {
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return nil, unix.EBADF
	}
	if err := fs.namespace.lock(false); err != nil {
		fs.lifetime.RUnlock()
		return nil, err
	}
	release, err := fs.acquireBuckets(write, index)
	if err != nil {
		fs.namespace.unlock(false)
		fs.lifetime.RUnlock()
		return nil, err
	}
	return func() {
		release()
		fs.namespace.unlock(false)
		fs.lifetime.RUnlock()
	}, nil
}

func (fs *hostState) acquireBuckets(write bool, indices ...uint8) (func(), error) {
	sort.Slice(indices, func(i, j int) bool { return indices[i] < indices[j] })
	var ordered []*bucket
	for i, index := range indices {
		if i == 0 || index != indices[i-1] {
			ordered = append(ordered, &fs.buckets[index])
		}
	}
	locked := 0
	unlock := func() {
		for i := locked - 1; i >= 0; i-- {
			ordered[i].unlock(write)
		}
	}
	for _, b := range ordered {
		if err := b.lock(write); err != nil {
			unlock()
			return nil, err
		}
		locked++
	}
	return unlock, nil
}

func (fs *hostState) recover(ids []fileID, files ...*hostFile) (int, error) {
	fs.lifetime.RLock()
	defer fs.lifetime.RUnlock()
	if fs.closed {
		return 0, unix.EBADF
	}
	if err := fs.namespace.lock(true); err != nil {
		return 0, err
	}
	defer fs.namespace.unlock(true)
	return fs.recoverLocked(ids, files...)
}

// The namespace lease drains live readers and writers before recovery.
// Locator traversal can temporarily adjust ancestor modes, so fixed inode
// readers participate too even when that ancestor has no recovery record yet.
func (fs *hostState) recoverLocked(ids []fileID, files ...*hostFile) (int, error) {
	pending, err := fs.pendingRecords(ids...)
	if err != nil || len(pending) == 0 {
		return 0, err
	}
	retired := 0
	var failures []error
	for _, decision := range pending {
		var indices []uint8
		for _, id := range decision.record.operation().lockScope() {
			if id.ino != 0 {
				indices = append(indices, id.bucket())
			}
		}
		release, err := fs.acquireBuckets(true, indices...)
		if err != nil {
			return retired, err
		}
		op := decision.record.operation()
		op.records = decision.refs
		err = op.recover(fs, files...)
		if err == nil {
			if doneErr := op.done(fs); doneErr != nil {
				err = doneErr
			} else {
				retired++
			}
		}
		release()
		if !errors.Is(err, errUnlocated) {
			failures = append(failures, err)
		}
	}
	return retired, fs.failure(failures...)
}

// pendingRecords collects the decisions that concern ids, one entry per record
// with every copy that must be retired with it.
func (fs *hostState) pendingRecords(ids ...fileID) ([]pendingDecision, error) {
	var result []pendingDecision
	position := make(map[uint64]int)
	var buckets []uint8
	if len(ids) == 0 {
		for index := 0; index < bucketCount; index++ {
			if fs.store.pending(uint8(index)) != 0 {
				buckets = append(buckets, uint8(index))
			}
		}
	} else {
		seen := make(map[uint8]struct{}, len(ids))
		for _, id := range ids {
			index := id.bucket()
			if _, duplicate := seen[index]; duplicate {
				continue
			}
			seen[index] = struct{}{}
			if fs.store.pending(index) != 0 {
				buckets = append(buckets, index)
			}
		}
	}
	for _, index := range buckets {
		table := fs.store.tables[index]
		if err := table.attach(); err != nil {
			return nil, err
		}
		for slot := 0; slot < metaRecordMax; slot++ {
			record, ok := table.record(slot)
			if !ok {
				continue
			}
			if len(ids) != 0 && !record.touches(ids) {
				continue
			}
			if where, duplicate := position[record.id]; duplicate {
				result[where].refs = append(result[where].refs, recordRef{bucket: index, slot: slot})
				continue
			}
			// One drain must retire the whole decision: a copy left behind in
			// another bucket would be replayed later with a stale base count.
			decision := pendingDecision{record: record}
			seen := make(map[uint8]struct{}, 3)
			for _, id := range record.operation().lockScope() {
				bucket := id.bucket()
				if _, duplicate := seen[bucket]; duplicate {
					continue
				}
				seen[bucket] = struct{}{}
				other := fs.store.tables[bucket]
				if err := other.attach(); err != nil {
					return nil, err
				}
				if copySlot, ok := other.recordByID(record.id); ok {
					decision.refs = append(decision.refs, recordRef{bucket: bucket, slot: copySlot})
				}
			}
			position[record.id] = len(result)
			result = append(result, decision)
		}
		table.recount()
	}
	return result, nil
}

// Recovery walks canonical native locators with temporary access handled by
// the same journal. It does not register roots or scan for inode numbers.
func (fs *hostState) openRecoveryPath(path string) (*hostFile, error) {
	if !filepath.IsAbs(path) {
		return nil, unix.EINVAL
	}
	fd, err := unix.Open("/", unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	current, err := fs.newFile(fd, false)
	if err != nil {
		return nil, err
	}
	for _, part := range strings.Split(strings.TrimPrefix(filepath.Clean(path), "/"), "/") {
		if part == "" {
			continue
		}
		next := -1
		err = current.tryAccessLocked(unix.S_IXUSR, func() error {
			var err error
			next, err = unix.Openat(current.FD(), part, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
			return err
		})
		current.Close()
		if err != nil {
			if next >= 0 {
				_ = unix.Close(next)
			}
			return nil, err
		}
		current, err = fs.newFile(next, false)
		if err != nil {
			return nil, err
		}
	}
	return current, nil
}

// lockNames observes entries under their parent locks, then takes only the
// participating buckets in a common order and revalidates the pinned names.
// An unconverted inode participates too; absence of a DB row is not a bypass.
func (fs *hostState) lockNames(write, moveDirs bool, extra []*hostFile, names ...*nameRef) (func(), error) {
	for _, n := range names {
		if !n.parent.validName(n.name) || n.parent.hidden(n.name) {
			return nil, unix.EINVAL
		}
	}
	closeNames := func() {
		for _, n := range names {
			n.close()
		}
	}
	for {
		files := append([]*hostFile(nil), extra...)
		for _, n := range names {
			err := n.parent.access(false, unix.S_IXUSR, func() error {
				var err error
				n.file, n.entry, err = n.parent.lookupEntryLocked(n.name, nil)
				return err
			})
			if err != nil && err != unix.ENOENT {
				closeNames()
				return nil, err
			}
			files = append(files, n.parent)
			if n.file != nil {
				files = append(files, n.file)
			}
		}
		exclusive := false
		if moveDirs {
			for _, n := range names {
				if n.file != nil && n.file.fileType == unix.S_IFDIR {
					exclusive = true
				}
			}
		}
		unlock, err := fs.lockSet(write, exclusive, files...)
		if err != nil {
			closeNames()
			return nil, err
		}
		release := func() {
			closeNames()
			unlock()
		}
		changed := false
		for _, n := range names {
			current := nameRef{parent: n.parent, name: n.name}
			observe := func() error {
				var err error
				current.file, current.entry, err = n.parent.lookupEntryLocked(n.name, nil)
				return err
			}
			if write {
				err = n.parent.tryAccessLocked(unix.S_IXUSR, observe)
			} else {
				err = observe()
			}
			if !write && (err == unix.EACCES || err == unix.EPERM) {
				// Temporary permission changes need EX on the whole set.
				// Release SH first; never upgrade or append a held bucket.
				write, changed = true, true
			} else if err != nil && err != unix.ENOENT {
				current.close()
				release()
				return nil, err
			} else if !n.matches(&current) {
				changed = true
			}
			current.close()
			if changed {
				break
			}
		}
		if !changed {
			return release, nil
		}
		release()
	}
}
