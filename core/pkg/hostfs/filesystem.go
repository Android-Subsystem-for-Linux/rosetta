//go:build linux || android

// Package hostfs supplies one host-file backend to directfs and its retained
// LISAFS service. Real modes/data stay on the original inode; only ownership,
// guest xattrs and emulated-link counts use the shared database.
package hostfs

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
)

const bucketCount = 256

// bucket coordinates real inodes hashed to one persistent directory inode.
// The directory is also the backing-file directory; flock does not lock its
// children automatically. Each Filesystem opens its own file description.
type bucket struct {
	path    string
	file    *os.File
	openMu  sync.Mutex
	gate    sync.RWMutex
	readMu  sync.Mutex
	readers int
}

type nameRef struct {
	parent *File
	name   string
	file   *File // Original inode, including through an l2s name.
	entry  *File // Actual directory entry, pinned until revalidation finishes.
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
	b.file = os.NewFile(uintptr(fd), "hostfs-bucket")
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

// Filesystem supplies a process-local view of shared host inode attributes.
// Neither the stored attributes nor link groups are partitioned by container.
type Filesystem struct {
	store      *store
	linkRoot   string
	hostUID    uint32
	hostGID    uint32
	lifetime   sync.RWMutex
	buckets    [bucketCount]bucket
	closed     bool
	closeOnce  sync.Once
	closeError error
}

func Open(dataDir string, resources assets.Resources) (*Filesystem, error) {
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
	dbDir := filepath.Join(dataDir, "databases")
	if err := os.MkdirAll(dbDir, 0o700); err != nil {
		return nil, err
	}
	s, err := openStore(filepath.Join(dbDir, "rosetta.db"), resources)
	if err != nil {
		return nil, err
	}
	fs := &Filesystem{store: s, linkRoot: filepath.Join(dataDir, "files", "l2s"), hostUID: uint32(os.Geteuid()), hostGID: uint32(os.Getegid())}
	for i := range fs.buckets {
		fs.buckets[i].path = filepath.Join(fs.linkRoot, fmt.Sprintf("%03d", i+1))
		// Keep these directories forever, even empty: replacing their inode
		// would let different processes hold different locks for one bucket.
		if err := os.MkdirAll(fs.buckets[i].path, 0o700); err != nil {
			_ = s.close()
			return nil, err
		}
	}
	return fs, nil
}

func (fs *Filesystem) Close() error {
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
		fs.closeError = errors.Join(fs.closeError, fs.store.close())
	})
	return fs.closeError
}

// Root implements gofer.HostFilesystem.Root and consumes the donated root FD.
// A fixed FD retains its identity after unlink; import never requires a name.
func (fs *Filesystem) Root(fd int, readonly bool) (gofer.HostFile, error) {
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

func (fs *Filesystem) procPath(fd int) string {
	return "/proc/self/fd/" + strconv.Itoa(fd)
}

func (fs *Filesystem) private(path string) bool {
	path = filepath.Clean(path)
	return path == fs.linkRoot || strings.HasPrefix(path, fs.linkRoot+"/")
}

// ResolveMount follows ordinary host symlinks and permits a managed alias's
// original inode, while keeping private backing names out of mount inputs.
func (fs *Filesystem) ResolveMount(path string) (string, error) {
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return "", err
	}
	if !fs.private(resolved) {
		return resolved, nil
	}
	if fs.private(path) {
		return "", unix.EACCES
	}
	target, err := os.Readlink(path)
	if err != nil || filepath.Clean(target) != resolved {
		return "", unix.EACCES
	}
	row, err := fs.store.findObject(filepath.Base(target))
	if err != nil {
		return "", err
	}
	if fs.body(row) != resolved {
		return "", unix.EACCES
	}
	return resolved, nil
}

func (fs *Filesystem) body(row linkCount) string {
	return filepath.Join(fs.buckets[row.id.bucket()].path, row.object)
}

// failure preserves cleanup diagnostics while returning the concrete errno
// required by the original VFS and LISAFS error boundaries.
func (fs *Filesystem) failure(failures ...error) error {
	err := errors.Join(failures...)
	if err == nil {
		return nil
	}
	log.Warningf("HostFS operation or cleanup failed: %v", err)
	var errno unix.Errno
	if errors.As(err, &errno) {
		return errno
	}
	return unix.EIO
}

func (fs *Filesystem) lockFiles(write bool, files ...*File) (func(), error) {
	indices := make([]uint8, 0, len(files))
	for _, f := range files {
		if f.fs != fs {
			return nil, unix.EXDEV
		}
		indices = append(indices, f.id.bucket())
	}
	return fs.lockBuckets(write, indices...)
}

func (fs *Filesystem) lockBuckets(write bool, indices ...uint8) (func(), error) {
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return nil, unix.EBADF
	}
	sort.Slice(indices, func(i, j int) bool { return indices[i] < indices[j] })
	ordered := make([]*bucket, 0, len(indices))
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
		fs.lifetime.RUnlock()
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

// lockNames observes entries under their parent locks, then takes only the
// participating buckets in a common order and revalidates the pinned names.
// An unconverted inode participates too; absence of a DB row is not a bypass.
func (fs *Filesystem) lockNames(write bool, extra []*File, names ...*nameRef) (func(), error) {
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
		files := append([]*File(nil), extra...)
		for _, n := range names {
			err := n.parent.access(false, unix.S_IXUSR, func() error {
				var err error
				n.file, n.entry, err = n.parent.lookupEntryLocked(n.name)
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
		unlock, err := fs.lockFiles(write, files...)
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
				current.file, current.entry, err = n.parent.lookupEntryLocked(n.name)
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

var _ gofer.HostFilesystem = (*Filesystem)(nil)
