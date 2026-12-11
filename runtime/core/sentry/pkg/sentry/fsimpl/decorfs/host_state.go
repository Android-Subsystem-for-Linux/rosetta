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
	"strconv"
	"strings"
	"sync"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/hostcompat"
	"gvisor.dev/gvisor/pkg/log"
)

const bucketCount = 256

type nameRef struct {
	parent *HostFile
	name   string
	file   *HostFile // Original inode, including through an l2s name.
	entry  *HostFile // Actual directory entry, pinned until revalidation finishes.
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

// Host owns metadata and inode coordination for one process: all mounts in a
// Kernel, or a caller outside any Sentry that prepares files guests will see,
// such as an image layer applier. Persistent attributes and link groups span
// all processes sharing the data directory.
type Host struct {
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

// OpenHost opens the shared state under dataDir/filesystem, creating it on
// first use, and recovers operations left by killed processes.
func OpenHost(dataDir string) (*Host, error) {
	return (&Host{}).open(dataDir)
}

func (fs *Host) open(dataDir string) (*Host, error) {
	if !filepath.IsAbs(dataDir) {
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
	for i := range fs.buckets {
		fs.buckets[i].table = s.tables[i]
	}
	var parent unix.Statx_t
	if err := hostcompat.Statx(unix.AT_FDCWD, filepath.Dir(fs.linkRoot), unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &parent); err != nil {
		_ = fs.store.close()
		return nil, err
	}
	fs.linkParent = fileID{unix.Mkdev(parent.Dev_major, parent.Dev_minor), parent.Ino}
	if err := fs.recover(); err != nil {
		log.Warningf("decorfs deferred recovery: %v", err)
	}
	return fs, nil
}

func (fs *Host) Close() error {
	fs.closeOnce.Do(func() {
		// Every lock set holds a read lease, including while waiting for flock.
		// Closing cannot invalidate a lock carrier still used by an operation.
		fs.lifetime.Lock()
		defer fs.lifetime.Unlock()
		fs.closed = true
		fs.closeError = fs.flush()
		for i := range fs.buckets {
			if f := fs.buckets[i].file; f != nil {
				fs.closeError = errors.Join(fs.closeError, f.Close())
			}
		}
		if fs.namespace.file != nil {
			fs.closeError = errors.Join(fs.closeError, fs.namespace.file.Close())
		}
		fs.closeError = errors.Join(fs.closeError, fs.store.close())
	})
	return fs.closeError
}

func (*Host) procPath(fd int) string {
	return "/proc/self/fd/" + strconv.Itoa(fd)
}

func (fs *Host) private(path string) bool {
	path = filepath.Clean(path)
	return path == fs.linkRoot || strings.HasPrefix(path, fs.linkRoot+"/")
}

// Resolve pins the inode at an absolute host path before releasing namespace
// coordination. The returned reference is owned by the caller, including
// across path removal.
func (fs *Host) Resolve(path string, readonly bool) (*HostFile, error) {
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
	if err := fs.recoverLocked(nil); err != nil {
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
	file, err := fs.openRecoveryPath(resolved, true)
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

// RemoveAll removes target and everything below it through decorfs, adding
// missing owner permissions on read-only directories and releasing l2s
// backing objects. A missing path is not an error.
func (fs *Host) RemoveAll(target string) error {
	clean := filepath.Clean(target)
	parentPath := filepath.Dir(clean)
	if parentPath == clean {
		return unix.EINVAL
	}
	parent, err := fs.Resolve(parentPath, false)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer parent.Close()
	return parent.RemoveAll(filepath.Base(clean))
}

// bodyIndex validates that path is a body inside the private tree and returns
// the bucket directory it lives in.
func (fs *Host) bodyIndex(path string) (uint8, bool) {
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

func (fs *Host) body(row linkCount) string {
	return filepath.Join(fs.buckets[row.id.bucket()].path, row.object)
}

// failure preserves cleanup diagnostics while returning the concrete errno
// required by the VFS and host syscall error boundaries.
func (*Host) failure(failures ...error) error {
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

func (fs *Host) step(point string, op *operation) {
	if fs.onStep != nil {
		fs.onStep(point, op)
	}
}

func (fs *Host) recover() error {
	fs.lifetime.RLock()
	defer fs.lifetime.RUnlock()
	if fs.closed {
		return unix.EBADF
	}
	if err := fs.namespace.lock(true); err != nil {
		return err
	}
	defer fs.namespace.unlock(true)
	return fs.recoverLocked(nil)
}

// recoverLocked runs under the exclusive name barrier, which drains every
// writer, so each recorded decision belongs to an operation that ended.
func (fs *Host) recoverLocked(ids []fileID, files ...*HostFile) error {
	pending, err := fs.pendingRecords(ids...)
	if err != nil {
		return err
	}
	var failures []error
	for _, decision := range pending {
		op := decision.record.operation()
		op.records = decision.refs
		release, err := op.lockBuckets(fs)
		if err != nil {
			return err
		}
		err = op.failLocked(fs, files...)
		release()
		if !errors.Is(err, errUnlocated) {
			failures = append(failures, err)
		}
	}
	return fs.failure(failures...)
}

// pendingRecords collects the decisions that concern ids, one entry per record
// with every copy that must be retired with it.
func (fs *Host) pendingRecords(ids ...fileID) ([]pendingDecision, error) {
	var result []pendingDecision
	position := make(map[uint64]int)
	var buckets []uint8
	if len(ids) == 0 {
		for index := range bucketCount {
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
		fs.store.state.settle(index)
		if err := table.attach(); err != nil {
			return nil, err
		}
		for slot := range metaRecordMax {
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
				fs.store.state.settle(bucket)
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

// openRecoveryPath walks a canonical native locator under the exclusive name
// barrier. It does not register roots or scan for inode numbers. Search
// permission an ancestor lacks is added under that ancestor's exclusive lease,
// so observations never see the temporary mode. A caller that already holds
// participant buckets passes wait=false: it must not wait for another bucket,
// and a busy ancestor leaves the decision to a later access.
func (fs *Host) openRecoveryPath(path string, wait bool) (*HostFile, error) {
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
		open := func() error {
			var err error
			next, err = unix.Openat(current.FD(), part, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
			return err
		}
		err = open()
		if errors.Is(err, unix.EACCES) || errors.Is(err, unix.EPERM) {
			err = fs.searchAncestor(current, wait, err, open)
		}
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

// searchAncestor retries a denied step of openRecoveryPath with temporary
// search permission on dir. Under the exclusive name barrier, a bucket this
// process holds exclusively can only be one of the recovery's participants.
func (fs *Host) searchAncestor(dir *HostFile, wait bool, denied error, open func() error) error {
	b := &fs.buckets[dir.id.bucket()]
	if !b.table.exclusive.Load() {
		if wait {
			if err := b.lock(true); err != nil {
				return err
			}
		} else if locked, err := b.tryLock(); !locked {
			if err != nil {
				return err
			}
			return errUnlocated
		}
		defer b.unlock(true)
	}
	return dir.retryAccessLocked(unix.S_IXUSR, denied, open)
}

// lockNames observes entries, then takes the participating buckets exclusively
// in a common order and revalidates the pinned names. An unconverted inode
// participates too; absence of a slot is not a bypass.
func (fs *Host) lockNames(moveDirs bool, extra []*HostFile, names ...*nameRef) (func(), error) {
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
		files := append([]*HostFile(nil), extra...)
		for _, n := range names {
			err := n.parent.access(unix.S_IXUSR, func() error {
				var err error
				n.file, n.entry, err = n.parent.lookupEntryLocked(n.name, nil)
				return err
			})
			if err != nil && !errors.Is(err, unix.ENOENT) {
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
		lease, err := fs.lockSet(true, exclusive, files...)
		if err != nil {
			closeNames()
			return nil, err
		}
		release := func() {
			closeNames()
			lease.release()
		}
		changed := false
		for _, n := range names {
			current := nameRef{parent: n.parent, name: n.name}
			err = n.parent.tryAccessLocked(unix.S_IXUSR, func() error {
				var err error
				current.file, current.entry, err = n.parent.lookupEntryLocked(n.name, nil)
				return err
			})
			if err != nil && !errors.Is(err, unix.ENOENT) {
				current.close()
				release()
				return nil, err
			}
			changed = !n.matches(&current)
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
