//go:build linux || android

// Package decorfs provides a host-backed storage and metadata engine for
// unprivileged Linux/Android processes.
//
// Real modes and data stay on the original host inode; only non-default
// ownership, guest xattrs and emulated-link counts use the shared metadata
// tables. Storage updates use eventual consistency with startup Quick Scrub
// and explicit full Scrub repair.
package decorfs

import (
	"errors"
	"log"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs/internal/statx"
	"golang.org/x/sys/unix"
)

const bucketCount = 256

type nameRef struct {
	parent *HostFile
	name   string
}

// Host owns metadata and inode coordination for one process: all mounts in a
// Kernel, or a caller outside any Sentry that prepares files guests will see,
// such as an image layer applier. Persistent attributes and link groups span
// all processes sharing the data directory.
type Host struct {
	store       *store
	linkRoot    string
	bucketsRoot string
	// linkParent is the host directory that contains linkRoot. Hiding the
	// private name by inode covers every alias without resolving FD paths.
	linkParent     fileID
	hostUID        uint32
	hostGID        uint32
	lifetime       sync.RWMutex
	l2sMu          sync.Mutex
	buckets        [bucketCount]bucket
	onDAC          func(point string, id fileID)
	recoveredDirty atomic.Bool
	closed         bool
	closeOnce      sync.Once
	closeError     error
}

// OpenHost opens the shared state under dataDir/decorfs, creating it on
// first use, and runs a nonblocking Quick Scrub to settle dead leases and
// restore interrupted temporary DAC widenings.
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
	fs.linkRoot = filepath.Join(dataDir, "decorfs")
	fs.bucketsRoot = filepath.Join(fs.linkRoot, "buckets")
	fs.hostUID, fs.hostGID = uint32(os.Geteuid()), uint32(os.Getegid())
	if err := os.MkdirAll(fs.bucketsRoot, 0o700); err != nil {
		return nil, err
	}
	entries, err := os.ReadDir(fs.bucketsRoot)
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
		path := filepath.Join(fs.bucketsRoot, name)
		fs.buckets[i].path = path
		if _, exists := directories[name]; !exists {
			if err := os.MkdirAll(path, 0o700); err != nil {
				return nil, err
			}
		}
	}
	s, err := openStore(fs.linkRoot, fs.bucketsRoot)
	if err != nil {
		return nil, err
	}
	fs.store = s
	for i := range fs.buckets {
		fs.buckets[i].table = s.tables[i]
	}
	var parent unix.Statx_t
	if err := statx.Statx(unix.AT_FDCWD, filepath.Dir(fs.linkRoot), unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &parent); err != nil {
		_ = fs.store.close()
		return nil, err
	}
	fs.linkParent = fileID{unix.Mkdev(parent.Dev_major, parent.Dev_minor), parent.Ino}
	if report, err := fs.quickScrub(); err != nil {
		log.Printf("decorfs quick scrub: %v", err)
	} else if report.Repaired() {
		fs.recoveredDirty.Store(true)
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

// Resolve pins the inode at an absolute host path. The returned reference is
// owned by the caller, including across path removal.
func (fs *Host) Resolve(path string, readonly bool) (*HostFile, error) {
	fs.lifetime.RLock()
	defer fs.lifetime.RUnlock()
	if fs.closed {
		return nil, unix.EBADF
	}
	if !filepath.IsAbs(path) || fs.private(path) {
		return nil, unix.EACCES
	}
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		if !errors.Is(err, unix.EACCES) && !errors.Is(err, unix.EPERM) {
			return nil, err
		}
		file, walkErr := fs.openRestrictedPath(filepath.Clean(path), nil, true)
		if walkErr != nil {
			return nil, walkErr
		}
		file.readonly = readonly
		return file, nil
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
	fd, err := unix.Open(resolved, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	var file *HostFile
	if err == nil {
		file, err = fs.newFile(fd, readonly)
	} else if errors.Is(err, unix.EACCES) || errors.Is(err, unix.EPERM) {
		file, err = fs.openRestrictedPath(resolved, nil, false)
	}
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

type bucketLockOrderError struct {
	bucket uint8
}

func (bucketLockOrderError) Error() string {
	return "decorfs: bucket lock order retry required"
}

const maxResolveSymlinks = 40

func splitPathParts(p string) []string {
	var parts []string
	for _, seg := range strings.Split(p, "/") {
		if seg != "" && seg != "." {
			parts = append(parts, seg)
		}
	}
	return parts
}

// openRestrictedPath walks an absolute path component by component, temporarily
// widening search permission on any owned ancestor that denies traversal.
// held lists the bucket indices already locked exclusively by the caller, or
// nil when no bucket lock is held. When followSymlinks is true, symlinks are
// resolved while keeping the private decorfs tree inaccessible (except valid
// final managed l2s aliases).
func (fs *Host) openRestrictedPath(path string, held []uint8, followSymlinks bool) (*HostFile, error) {
	if !filepath.IsAbs(path) {
		return nil, unix.EINVAL
	}
	openRoot := func() (*HostFile, error) {
		fd, err := unix.Open("/", unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		if err != nil {
			return nil, err
		}
		return fs.newFile(fd, false)
	}
	current, err := openRoot()
	if err != nil {
		return nil, err
	}
	parts := splitPathParts(filepath.Clean(path))
	symlinks := 0
	for len(parts) > 0 {
		part := parts[0]
		parts = parts[1:]
		if followSymlinks && current.hidden(part) {
			current.Close()
			return nil, unix.EACCES
		}
		next := -1
		open := func() error {
			var err error
			next, err = unix.Openat(current.FD(), part, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
			return err
		}
		err = open()
		if errors.Is(err, unix.EACCES) || errors.Is(err, unix.EPERM) {
			err = fs.searchRestrictedAncestor(current, held, err, open)
		}
		if err != nil {
			current.Close()
			if next >= 0 {
				_ = unix.Close(next)
			}
			return nil, err
		}
		child, err := fs.newFile(next, false)
		if err != nil {
			current.Close()
			return nil, err
		}
		if !followSymlinks || child.fileType != unix.S_IFLNK {
			current.Close()
			current = child
			continue
		}
		symlinks++
		if symlinks > maxResolveSymlinks {
			child.Close()
			current.Close()
			return nil, unix.ELOOP
		}
		target, err := child.readlinkFD(child.FD())
		child.Close()
		if err != nil {
			current.Close()
			return nil, err
		}
		if fs.private(target) {
			if len(parts) != 0 {
				current.Close()
				return nil, unix.EACCES
			}
			managedBucket, ok := fs.bodyIndex(target)
			if !ok {
				current.Close()
				return nil, unix.EACCES
			}
			current.Close()
			bodyFD, err := unix.Open(filepath.Clean(target), unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
			if err != nil {
				return nil, err
			}
			body, err := fs.newFile(bodyFD, false)
			if err != nil {
				return nil, err
			}
			if body.id.bucket() != managedBucket {
				body.Close()
				return nil, unix.ESTALE
			}
			return body, nil
		}
		targetParts := splitPathParts(target)
		if filepath.IsAbs(target) {
			current.Close()
			current, err = openRoot()
			if err != nil {
				return nil, err
			}
		}
		parts = append(targetParts, parts...)
	}
	return current, nil
}

func (fs *Host) searchRestrictedAncestor(dir *HostFile, held []uint8, denied error, open func() error) error {
	bucket := dir.id.bucket()
	if slices.Contains(held, bucket) {
		return dir.retryAccessLocked(unix.S_IXUSR, denied, open)
	}
	if len(held) > 0 {
		// Caller already holds bucket locks; release and re-lock all needed
		// buckets in ascending order to prevent ABBA deadlocks.
		return bucketLockOrderError{bucket: bucket}
	}
	b := &fs.buckets[bucket]
	if err := b.lock(true); err != nil {
		return err
	}
	defer b.unlock(true)
	return dir.retryAccessLocked(unix.S_IXUSR, denied, open)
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
	if filepath.Dir(dir) != fs.bucketsRoot || !isObjectName(name) {
		return 0, false
	}
	base := filepath.Base(dir)
	index, err := strconv.Atoi(base)
	if err != nil || index < 0 || index >= bucketCount || base != bucketName(uint8(index)) {
		return 0, false
	}
	return uint8(index), true
}

func isObjectName(name string) bool {
	if len(name) != 32 {
		return false
	}
	for i := range len(name) {
		c := name[i]
		if (c < '0' || c > '9') && (c < 'a' || c > 'f') {
			return false
		}
	}
	return true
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
	log.Printf("decorfs operation or cleanup failed: %v", err)
	var errno unix.Errno
	if errors.As(err, &errno) {
		return errno
	}
	return unix.EIO
}
