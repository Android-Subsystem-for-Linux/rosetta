//go:build linux || android

package decorfs

import (
	"errors"
	"os"
	"slices"
	"sync"

	"golang.org/x/sys/unix"
)

// bucket coordinates real inodes hashed to one persistent directory inode.
// The directory is also the backing-file directory; flock does not lock its
// children automatically. Each Host opens its own file description.
//
// Within a process, gate keeps a writer apart from readers and observations;
// readers share the single kernel SH taken by the first of them.
type bucket struct {
	path      string
	table     *bucketTable
	file      *os.File
	openMu    sync.Mutex
	gate      sync.RWMutex
	readMu    sync.Mutex
	readers   int
	dacStack  []dacRecord
	activeMu  sync.Mutex
	activeIDs map[fileID]int
}

func (fs *Host) trackOpen(id fileID) {
	b := &fs.buckets[id.bucket()]
	b.activeMu.Lock()
	if b.activeIDs == nil {
		b.activeIDs = make(map[fileID]int)
	}
	b.activeIDs[id]++
	b.activeMu.Unlock()
}

func (fs *Host) untrackOpen(id fileID) {
	b := &fs.buckets[id.bucket()]
	b.activeMu.Lock()
	if n := b.activeIDs[id]; n <= 1 {
		delete(b.activeIDs, id)
	} else {
		b.activeIDs[id] = n - 1
	}
	b.activeMu.Unlock()
}

func (fs *Host) snapshotActiveIDs(idx uint8) map[fileID]struct{} {
	b := &fs.buckets[idx]
	b.activeMu.Lock()
	defer b.activeMu.Unlock()
	if len(b.activeIDs) == 0 {
		return nil
	}
	out := make(map[fileID]struct{}, len(b.activeIDs))
	for id := range b.activeIDs {
		out[id] = struct{}{}
	}
	return out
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
		b.table.enter()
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
	b.table.read()
	b.table.state.settle(b.table.index)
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
		if errors.Is(err, unix.EWOULDBLOCK) || errors.Is(err, unix.EAGAIN) {
			return false, nil
		}
		return false, err
	}
	b.table.enter()
	return true, nil
}

func (b *bucket) unlock(write bool) {
	if write {
		b.table.leave()
		_ = b.flock(unix.LOCK_UN)
		b.gate.Unlock()
		return
	}
	b.table.done()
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

func (fs *Host) lockFiles(write bool, files ...*HostFile) (func(), error) {
	var buf [4]uint8
	indices := buf[:0]
	for _, f := range files {
		if f.fs != fs {
			return nil, unix.EXDEV
		}
		indices = append(indices, f.id.bucket())
	}
	return fs.lockBuckets(write, indices...)
}

func (fs *Host) lockBuckets(write bool, indices ...uint8) (func(), error) {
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
	return func() {
		release()
		fs.lifetime.RUnlock()
	}, nil
}

func (fs *Host) acquireBuckets(write bool, indices ...uint8) (func(), error) {
	slices.Sort(indices)
	var buf [4]*bucket
	ordered := buf[:0]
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

func (fs *Host) tryAcquireBuckets(indices ...uint8) (func(), bool, error) {
	slices.Sort(indices)
	var buf [4]*bucket
	ordered := buf[:0]
	for i, index := range indices {
		if i == 0 || index != indices[i-1] {
			ordered = append(ordered, &fs.buckets[index])
		}
	}
	locked := 0
	unlock := func() {
		for i := locked - 1; i >= 0; i-- {
			ordered[i].unlock(true)
		}
	}
	for _, b := range ordered {
		ok, err := b.tryLock()
		if err != nil || !ok {
			unlock()
			return nil, false, err
		}
		locked++
	}
	return unlock, true, nil
}

// lockL2SConvert serializes first-time l2s hardlink conversions across
// processes via the state page file descriptor, ahead of any bucket lock.
func (fs *Host) lockL2SConvert() (func(), error) {
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return nil, unix.EBADF
	}
	fs.l2sMu.Lock()
	if err := fs.store.state.flock(unix.LOCK_EX); err != nil {
		fs.l2sMu.Unlock()
		fs.lifetime.RUnlock()
		return nil, err
	}
	fs.store.state.bumpL2SConvertSeq()
	fs.store.state.setL2SConverting(1)
	return func() {
		fs.store.state.setL2SConverting(0)
		_ = fs.store.state.flock(unix.LOCK_UN)
		fs.l2sMu.Unlock()
		fs.lifetime.RUnlock()
	}, nil
}

// waitL2SConvert waits for any in-flight first-time l2s conversion to finish,
// or clears the flag immediately if the previous converter died.
func (fs *Host) waitL2SConvert() error {
	if fs.store.state.l2sConverting() == 0 {
		return nil
	}
	fs.lifetime.RLock()
	if fs.closed {
		fs.lifetime.RUnlock()
		return unix.EBADF
	}
	defer fs.lifetime.RUnlock()
	fs.l2sMu.Lock()
	defer fs.l2sMu.Unlock()
	err := fs.store.state.flock(unix.LOCK_EX | unix.LOCK_NB)
	if err == nil {
		fs.store.state.setL2SConverting(0)
		_ = fs.store.state.flock(unix.LOCK_UN)
		return nil
	}
	if !errors.Is(err, unix.EWOULDBLOCK) && !errors.Is(err, unix.EAGAIN) {
		return err
	}
	if err := fs.store.state.flock(unix.LOCK_SH); err != nil {
		return err
	}
	_ = fs.store.state.flock(unix.LOCK_UN)
	return nil
}

// observe runs a read-only observation of files without kernel leases. Writers
// move the lease sequence of their buckets on entry and exit, so a run that saw
// the same even value before and after read a state no writer touched.
// Otherwise observe repeats it under shared leases: fn may run twice and must
// release what an earlier run produced.
func (fs *Host) observe(fn func() error, files ...*HostFile) error {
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
		fs.buckets[index].gate.RLock()
		fs.store.tables[index].read()
		lease := state.lease(index)
		leases = append(leases, lease)
		stable = stable && lease&1 == 0
	}
	var err error
	if stable {
		err = fn()
		memoryFenceReads()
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
