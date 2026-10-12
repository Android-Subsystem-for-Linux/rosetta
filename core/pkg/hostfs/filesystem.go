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
	"gvisor.dev/gvisor/pkg/hostcompat"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
)

type root struct {
	key, path string
	file      *os.File
	gate      sync.RWMutex
	readMu    sync.Mutex
	readers   int
}

type nameRef struct {
	parent *File
	name   string
	file   *File
}

func (r *root) lock(write bool) error {
	if write {
		r.gate.Lock()
		if err := r.flock(unix.LOCK_EX); err != nil {
			r.gate.Unlock()
			return err
		}
		return nil
	}
	r.gate.RLock()
	r.readMu.Lock()
	defer r.readMu.Unlock()
	if r.readers == 0 {
		if err := r.flock(unix.LOCK_SH); err != nil {
			r.gate.RUnlock()
			return err
		}
	}
	r.readers++
	return nil
}

func (r *root) unlock(write bool) {
	if write {
		_ = r.flock(unix.LOCK_UN)
		r.gate.Unlock()
		return
	}
	r.readMu.Lock()
	r.readers--
	if r.readers == 0 {
		_ = r.flock(unix.LOCK_UN)
	}
	r.readMu.Unlock()
	r.gate.RUnlock()
}

func (r *root) flock(operation int) error {
	for {
		err := unix.Flock(int(r.file.Fd()), operation)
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
	mu         sync.Mutex
	roots      map[string]*root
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
	return &Filesystem{store: s, linkRoot: filepath.Join(dataDir, "files", "l2s"), hostUID: uint32(os.Geteuid()), hostGID: uint32(os.Getegid()), roots: make(map[string]*root)}, nil
}

func (fs *Filesystem) Close() error {
	fs.closeOnce.Do(func() {
		fs.mu.Lock()
		fs.closed = true
		for _, r := range fs.roots {
			if err := r.file.Close(); err != nil && fs.closeError == nil {
				fs.closeError = err
			}
		}
		fs.mu.Unlock()
		if err := fs.store.close(); err != nil && fs.closeError == nil {
			fs.closeError = err
		}
	})
	return fs.closeError
}

func (fs *Filesystem) rootFor(key, path string) (*root, error) {
	if key == "" || strings.ContainsAny(key, "/\\") || key == "." || key == ".." {
		return nil, unix.EINVAL
	}
	fs.mu.Lock()
	defer fs.mu.Unlock()
	if fs.closed {
		return nil, unix.EBADF
	}
	if r := fs.roots[key]; r != nil {
		if path != "" && r.path == "" {
			r.path = path
		}
		return r, nil
	}
	dir := filepath.Join(fs.linkRoot, key)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	fd, err := unix.Open(filepath.Join(dir, "lock"), unix.O_CREAT|unix.O_RDWR|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0o600)
	if err != nil {
		return nil, err
	}
	r := &root{key: key, path: path, file: os.NewFile(uintptr(fd), "hostfs-root-lock")}
	fs.roots[key] = r
	return r, nil
}

// Root implements gofer.HostFilesystem.Root and consumes the donated root FD.
func (fs *Filesystem) Root(fd int, readonly bool) (gofer.HostFile, error) {
	var stat unix.Statx_t
	if err := hostcompat.Statx(fd, "", unix.AT_EMPTY_PATH|unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	path, err := os.Readlink(fs.procPath(fd))
	if err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	// Root imports a fixed FD from a validated mount source; a later unlink
	// must not turn that live inode into a failed pathname lookup.
	if uint32(stat.Mode)&unix.S_IFMT != unix.S_IFDIR {
		id := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
		row, found, err := fs.store.findLink(id)
		if err != nil {
			_ = unix.Close(fd)
			return nil, err
		}
		if found {
			r, err := fs.rootFor(row.root, "")
			if err != nil {
				_ = unix.Close(fd)
				return nil, err
			}
			return fs.newFile(fd, r, readonly)
		}
	}
	key := fmt.Sprintf("%x-%x", unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino)
	fs.mu.Lock()
	longest := 0
	for _, r := range fs.roots {
		if r.path != "" && (path == r.path || strings.HasPrefix(path, r.path+"/")) && len(r.path) > longest {
			key, longest = r.key, len(r.path)
		}
	}
	fs.mu.Unlock()
	r, err := fs.rootFor(key, path)
	if err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	return fs.newFile(fd, r, readonly)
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
	return filepath.Join(fs.linkRoot, row.root, row.object)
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

func (fs *Filesystem) lockRoots(write bool, roots ...*root) (func(), error) {
	byKey := make(map[string]*root, len(roots))
	for _, r := range roots {
		byKey[r.key] = r
	}
	ordered := make([]*root, 0, len(byKey))
	for _, r := range byKey {
		ordered = append(ordered, r)
	}
	sort.Slice(ordered, func(i, j int) bool { return ordered[i].key < ordered[j].key })
	locked := 0
	unlock := func() {
		for i := locked - 1; i >= 0; i-- {
			ordered[i].unlock(write)
		}
	}
	for _, r := range ordered {
		if err := r.lock(write); err != nil {
			unlock()
			return nil, err
		}
		locked++
	}
	return unlock, nil
}

// lockNames pins the current entries while holding all participating root
// locks. A link group may live under a different bind root; discover its lock,
// then retry in sorted order rather than upgrading a held lock out of order.
func (fs *Filesystem) lockNames(extra []*File, names ...*nameRef) (func(), error) {
	roots := make(map[string]*root)
	for _, f := range extra {
		roots[f.root.key] = f.root
	}
	for _, n := range names {
		if !n.parent.validName(n.name) || n.parent.hidden(n.name) {
			return nil, unix.EINVAL
		}
		roots[n.parent.root.key] = n.parent.root
	}
	for {
		list := make([]*root, 0, len(roots))
		for _, r := range roots {
			list = append(list, r)
		}
		unlock, err := fs.lockRoots(true, list...)
		if err != nil {
			return nil, err
		}
		release := func() {
			for _, n := range names {
				if n.file != nil {
					n.file.Close()
					n.file = nil
				}
			}
			unlock()
		}
		files := append([]*File(nil), extra...)
		for _, n := range names {
			err = n.parent.tryAccessLocked(unix.S_IXUSR, func() error {
				var err error
				n.file, err = n.parent.lookupLocked(n.name)
				return err
			})
			if err != nil && err != unix.ENOENT {
				release()
				return nil, err
			}
			if n.file != nil {
				files = append(files, n.file)
			}
		}
		missing := make(map[string]*root)
		for _, f := range files {
			row, found, err := fs.store.findLink(f.id)
			if err != nil {
				release()
				return nil, err
			}
			if found && roots[row.root] == nil {
				r, err := fs.rootFor(row.root, "")
				if err != nil {
					release()
					return nil, err
				}
				missing[row.root] = r
			}
		}
		if len(missing) == 0 {
			return release, nil
		}
		release()
		for key, r := range missing {
			roots[key] = r
		}
	}
}

var _ gofer.HostFilesystem = (*Filesystem)(nil)
