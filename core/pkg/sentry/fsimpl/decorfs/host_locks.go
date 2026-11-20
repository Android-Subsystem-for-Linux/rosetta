//go:build linux || android

package decorfs

import (
	"os"
	"slices"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sync"
)

// bucket coordinates real inodes hashed to one persistent directory inode.
// The directory is also the backing-file directory; flock does not lock its
// children automatically. Each hostState opens its own file description.
//
// Within a process, gate keeps a writer apart from readers and observations;
// readers share the single kernel SH taken by the first of them.
type bucket struct {
	path    string
	table   *bucketTable // nil for the name barrier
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
		b.enter()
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
	if b.table != nil {
		b.table.read()
		b.table.state.settle(b.table.index)
	}
	return nil
}

// tryLock takes the exclusive lease only if no holder has to be waited for.
func (b *bucket) tryLock() (bool, error) {
	if err := b.open(); err != nil {
		return false, err
	}
	if !b.gate.TryLock() {
		return false, nil
	}
	if err := b.flock(unix.LOCK_EX | unix.LOCK_NB); err != nil {
		b.gate.Unlock()
		if err == unix.EWOULDBLOCK {
			return false, nil
		}
		return false, err
	}
	b.enter()
	return true, nil
}

func (b *bucket) enter() {
	if b.table != nil {
		b.table.enter()
	}
}

func (b *bucket) unlock(write bool) {
	if write {
		if b.table != nil {
			b.table.leave()
		}
		_ = b.flock(unix.LOCK_UN)
		b.gate.Unlock()
		return
	}
	if b.table != nil {
		b.table.done()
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

// A create keeps the name barrier while switching from parent to child
// buckets. Other operations release both together.
type fileLease struct {
	fs             *hostState
	namespace      bool
	exclusive      bool
	releaseBuckets func()
}

func (l fileLease) releaseNamespace() {
	if l.namespace {
		l.fs.namespace.unlock(l.exclusive)
	}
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

// lockSet takes the buckets of files. Writers also hold the name barrier SH,
// so recovery and directory moves drain them by taking it EX. Readers skip the
// barrier unless a pending decision sends them to recovery.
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
		lease := fileLease{fs: fs, namespace: write || exclusive, exclusive: exclusive}
		if lease.namespace {
			if err := fs.namespace.lock(exclusive); err != nil {
				fs.lifetime.RUnlock()
				return fileLease{}, err
			}
		}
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
		// Recovery needs EX. Release all buckets before the barrier, and keep
		// EX for this access so a new decision cannot race the handoff.
		release()
		if lease.namespace {
			fs.namespace.unlock(false)
		}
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

// observe runs a read-only observation of files without kernel leases. Writers
// move the lease sequence of their buckets on entry and exit, so a run that saw
// the same even value before and after, with no pending decision, read a state
// no writer touched. Otherwise observe repeats it under shared leases: fn may
// run twice and must release what an earlier run produced.
func (fs *hostState) observe(fn func() error, files ...*hostFile) error {
	var buffer [2]uint8
	indices := buffer[:0]
	for _, f := range files {
		if f.fs != fs {
			return unix.EXDEV
		}
		indices = append(indices, f.id.bucket())
	}
	slices.Sort(indices)
	indices = slices.Compact(indices)
	var leaseBuffer [2]uint32
	leases := leaseBuffer[:0]
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return unix.EBADF
	}
	state := fs.store.state
	stable := true
	for _, index := range indices {
		// The gate keeps this process's writers out of the run.
		fs.buckets[index].gate.RLock()
		fs.store.tables[index].read()
		lease := state.lease(index)
		leases = append(leases, lease)
		stable = stable && lease&1 == 0 && state.pending(index) == 0
	}
	var err error
	if stable {
		err = fn()
		sync.MemoryFenceReads()
		for i, index := range indices {
			stable = stable && state.lease(index) == leases[i]
		}
	}
	for i := len(indices) - 1; i >= 0; i-- {
		fs.store.tables[indices[i]].done()
		fs.buckets[indices[i]].gate.RUnlock()
	}
	fs.lifetime.RUnlock()
	if stable {
		return err
	}
	release, err := fs.lockFiles(false, files...)
	if err != nil {
		return err
	}
	defer release()
	return fn()
}
