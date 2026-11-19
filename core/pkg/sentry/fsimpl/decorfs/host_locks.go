//go:build linux || android

package decorfs

import (
	"os"
	"slices"
	"sync"

	"golang.org/x/sys/unix"
)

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

// A create keeps the namespace lease while switching from parent to child
// buckets. Other operations release both together.
type fileLease struct {
	fs             *hostState
	exclusive      bool
	releaseBuckets func()
}

func (l fileLease) releaseNamespace() {
	l.fs.namespace.unlock(l.exclusive)
	l.fs.lifetime.RUnlock()
}

func (l fileLease) release() {
	l.releaseBuckets()
	l.releaseNamespace()
}

func (fs *hostState) lockFiles(write bool, files ...*hostFile) (func(), error) {
	lease, err := fs.lockSet(write, false, files...)
	if err != nil {
		return nil, err
	}
	return lease.release, nil
}

func (fs *hostState) lockSet(write, exclusive bool, files ...*hostFile) (fileLease, error) {
	indices := make([]uint8, 0, len(files))
	ids := make([]fileID, 0, len(files))
	for _, f := range files {
		if f.fs != fs {
			return fileLease{}, unix.EXDEV
		}
		indices = append(indices, f.id.bucket())
		ids = append(ids, f.id)
	}
	if exclusive {
		ids = nil // Directory moves must settle every recorded locator.
	}
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return fileLease{}, unix.EBADF
	}
	for {
		if err := fs.namespace.lock(exclusive); err != nil {
			fs.lifetime.RUnlock()
			return fileLease{}, err
		}
		lease := fileLease{fs: fs, exclusive: exclusive}
		if exclusive {
			if err := fs.recoverLocked(ids, files...); err != nil {
				lease.releaseNamespace()
				return fileLease{}, err
			}
		}
		release, err := fs.acquireBuckets(write, indices...)
		if err != nil {
			lease.releaseNamespace()
			return fileLease{}, err
		}
		lease.releaseBuckets = release
		if exclusive || !slices.ContainsFunc(indices, func(i uint8) bool { return fs.store.pending(i) != 0 }) {
			return lease, nil
		}
		// Recovery needs EX. Release all buckets before dropping SH, and
		// keep EX for this access so a new decision cannot race the handoff.
		release()
		fs.namespace.unlock(false)
		exclusive = true
	}
}

func (fs *hostState) acquireBuckets(write bool, indices ...uint8) (func(), error) {
	slices.Sort(indices)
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
