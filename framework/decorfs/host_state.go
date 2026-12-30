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
	"fmt"
	"log"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"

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
	onL2S          func(point string)
	recoveredDirty bool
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
	if report, err := fs.quickScrub(true); err != nil {
		log.Printf("decorfs quick scrub: %v", err)
	} else if report.Repaired() {
		fs.recoveredDirty = true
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
		file, walkErr := fs.openRestrictedPath(filepath.Clean(path), nil)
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
		file, err = fs.openRestrictedPath(resolved, nil)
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

// openRestrictedPath walks an absolute path component by component, temporarily
// widening search permission on any owned ancestor that denies traversal.
// held lists the bucket indices already locked exclusively by the caller, or
// nil when no bucket lock is held.
func (fs *Host) openRestrictedPath(path string, held []uint8) (*HostFile, error) {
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
			err = fs.searchRestrictedAncestor(current, held, err, open)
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

func (fs *Host) dacHook(point string, id fileID) {
	if fs.onDAC != nil {
		fs.onDAC(point, id)
	}
}

func (fs *Host) dacPath(bucket uint8) string {
	return filepath.Join(fs.buckets[bucket].path, "dac")
}

// writeDAC records a temporary mode widening for bucket before chmod runs.
// Caller holds the bucket's exclusive lease.
func (fs *Host) writeDAC(bucket uint8, id fileID, added uint32, path string) error {
	if path == "" {
		return nil
	}
	payload := fmt.Sprintf("%d\n%d\n%d\n%s", id.dev, id.ino, added, path)
	if err := os.WriteFile(fs.dacPath(bucket), []byte(payload), 0o600); err != nil {
		return err
	}
	fs.store.state.setDACPending(bucket, true)
	return nil
}

// clearDAC removes bucket's temporary DAC journal after mode restoration.
// Caller holds the bucket's exclusive lease.
func (fs *Host) clearDAC(bucket uint8) error {
	err := os.Remove(fs.dacPath(bucket))
	if errors.Is(err, os.ErrNotExist) {
		err = nil
	}
	fs.store.state.setDACPending(bucket, false)
	return err
}

// restoreDAC repairs an interrupted temporary DAC widening for idx, acquiring
// any additional restricted-ancestor buckets in strict ascending order.
func (fs *Host) restoreDAC(idx uint8, tryOnly bool) (bool, error) {
	held := []uint8{idx}
	for {
		var unlock func()
		var err error
		if tryOnly {
			var ok bool
			unlock, ok, err = fs.tryAcquireBuckets(held...)
			if err != nil || !ok {
				return false, err
			}
		} else {
			unlock, err = fs.acquireBuckets(true, held...)
			if err != nil {
				return false, err
			}
		}
		restored, err := fs.restoreDACLocked(idx, held)
		unlock()
		var orderErr bucketLockOrderError
		if !errors.As(err, &orderErr) {
			return restored, err
		}
		held = append(held, orderErr.bucket)
	}
}

// restoreDACLocked repairs an interrupted temporary DAC widening for bucket.
// Caller holds exclusive leases for every bucket in held (including bucket)
// and fs.lifetime.RLock.
func (fs *Host) restoreDACLocked(bucket uint8, held []uint8) (bool, error) {
	data, err := os.ReadFile(fs.dacPath(bucket))
	if errors.Is(err, os.ErrNotExist) {
		fs.store.state.setDACPending(bucket, false)
		return false, nil
	}
	if err != nil {
		return false, err
	}
	lines := strings.SplitN(string(data), "\n", 4)
	if len(lines) != 4 {
		return false, fs.clearDAC(bucket)
	}
	dev, err1 := strconv.ParseUint(lines[0], 10, 64)
	ino, err2 := strconv.ParseUint(lines[1], 10, 64)
	added, err3 := strconv.ParseUint(lines[2], 10, 32)
	targetPath := lines[3]
	if err1 != nil || err2 != nil || err3 != nil || !filepath.IsAbs(targetPath) {
		return false, fs.clearDAC(bucket)
	}
	file, err := fs.openRestrictedPath(targetPath, held)
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ENOTDIR) {
		return false, fs.clearDAC(bucket)
	}
	if err != nil {
		return false, err
	}
	defer file.Close()
	if file.id != (fileID{dev: dev, ino: ino}) {
		return false, fs.clearDAC(bucket)
	}
	var current unix.Statx_t
	if err := file.rawStat(file.FD(), &current); err != nil {
		return false, err
	}
	if uint32(current.Mode)&uint32(added) != 0 {
		if err := file.chmodLocked(uint32(current.Mode) & 0o7777 &^ uint32(added)); err != nil {
			return false, err
		}
	}
	return true, fs.clearDAC(bucket)
}
