//go:build linux || android

package decorfs

import (
	"encoding/binary"
	"errors"
	"os"
	"path/filepath"
	"sync/atomic"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sync"
)

type tableMapping struct {
	data       []byte
	capacity   uint64
	generation uint32
}

type bucketTable struct {
	dir   string
	path  string
	index uint8
	state *stateFile

	// exclusive is set while this process holds the bucket's exclusive lease.
	exclusive atomic.Bool
	// dirty records an exclusive lease of this process since its last sync.
	dirty atomic.Bool
	// users counts the readers in this process that may hold a mapping outside
	// the exclusive lease. A user registers before loading the mapping, so once
	// the count reaches zero nobody holds one that was replaced.
	users atomic.Int32

	mu      sync.Mutex
	mapping atomic.Pointer[tableMapping]
	// retired holds replaced mappings that users may still read; the last user
	// to leave unmaps them. retired is protected by mu.
	retired    []*tableMapping
	hasRetired atomic.Bool
	absent     atomic.Bool
}

func newBucketTable(dir string, index uint8, state *stateFile) *bucketTable {
	return &bucketTable{dir: dir, path: filepath.Join(dir, "m"), index: index, state: state}
}

func (t *bucketTable) current() *tableMapping { return t.mapping.Load() }

// enter and leave bracket this process's exclusive lease on the bucket.
func (t *bucketTable) enter() {
	t.exclusive.Store(true)
	t.dirty.Store(true)
	t.state.enterWrite(t.index)
}

func (t *bucketTable) leave() {
	t.state.leaveWrite(t.index)
	t.exclusive.Store(false)
}

// read and done bracket a use of the mapping outside the exclusive lease.
func (t *bucketTable) read() { t.users.Add(1) }

func (t *bucketTable) done() {
	if t.users.Add(-1) != 0 || !t.hasRetired.Load() {
		return
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.users.Load() == 0 {
		if err := t.unmapRetiredLocked(); err != nil {
			log.Warningf("decorfs: unmap replaced table of bucket %03d: %v", t.index, err)
		}
	}
}

// replace installs next. Precondition: t.mu is held.
func (t *bucketTable) replace(next *tableMapping) error {
	if old := t.mapping.Swap(next); old != nil {
		t.retired = append(t.retired, old)
		t.hasRetired.Store(true)
	}
	if t.users.Load() != 0 {
		return nil
	}
	return t.unmapRetiredLocked()
}

func (t *bucketTable) unmapRetiredLocked() error {
	var failure error
	for _, m := range t.retired {
		failure = errors.Join(failure, unix.Munmap(m.data))
	}
	t.retired = nil
	t.hasRetired.Store(false)
	return failure
}

// close runs after every lease and observation has ended.
func (t *bucketTable) close() error {
	t.mu.Lock()
	defer t.mu.Unlock()
	if old := t.mapping.Swap(nil); old != nil {
		t.retired = append(t.retired, old)
	}
	return t.unmapRetiredLocked()
}

// attach maps the table's current generation. Without a lease, an observation
// can attach while a peer rewrites the table, which bumps the generation before
// the rename: a lease that is odd or moves during the open means the generation
// may not name the file opened. attach then maps nothing and fails, and the
// observation is repeated under a shared lease, which also settles a writer
// that died.
func (t *bucketTable) attach() error {
	generation := t.state.generation(t.index)
	m := t.current()
	if m != nil && m.generation == generation {
		return nil
	}
	if m == nil && t.absent.Load() && generation == 0 && !t.state.created(t.index) {
		return nil
	}
	// Readers can be the first to attach to the same generation.
	t.mu.Lock()
	defer t.mu.Unlock()
	lease := t.state.lease(t.index)
	generation = t.state.generation(t.index)
	if m := t.current(); m != nil && m.generation == generation {
		return nil
	}
	if lease&1 != 0 && !t.exclusive.Load() {
		return unix.EAGAIN
	}
	next, err := t.open()
	sync.MemoryFenceReads()
	if t.state.lease(t.index) != lease {
		if err == nil {
			_ = unix.Munmap(next.data)
		}
		return unix.EAGAIN
	}
	if errors.Is(err, os.ErrNotExist) {
		t.absent.Store(true)
		return t.replace(nil)
	}
	if err != nil {
		return err
	}
	t.state.markCreated(t.index)
	next.generation = generation
	return t.replace(next)
}

func (t *bucketTable) open() (*tableMapping, error) {
	file, err := os.OpenFile(t.path, os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	defer func() { _ = file.Close() }()
	info, err := file.Stat()
	if err != nil {
		return nil, err
	}
	size := info.Size()
	if size < metaPageSize || size > metaMaxFile {
		return nil, unix.EIO
	}
	data, err := unix.Mmap(int(file.Fd()), 0, int(size), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		return nil, err
	}
	mapping := &tableMapping{data: data}
	if err := mapping.validate(); err != nil {
		_ = unix.Munmap(data)
		return nil, err
	}
	return mapping, nil
}

func (t *bucketTable) rewrite(capacity uint64, size int64) error {
	temp := t.path + ".new"
	next, err := t.buildReplacement(temp, capacity, size)
	if err != nil {
		_ = os.Remove(temp)
		return err
	}
	// Lease holders cannot remap until rename succeeds or the writer exits, and
	// an observation that maps meanwhile sees the lease move and discards it.
	// Either way readers reopen the authoritative path.
	t.state.bumpGeneration(t.index)
	next.generation = t.state.generation(t.index)
	if err = faultAt("rewrite"); err == nil {
		err = os.Rename(temp, t.path)
	}
	if err != nil {
		_ = unix.Munmap(next.data)
		_ = os.Remove(temp)
		return err
	}
	t.mu.Lock()
	err = t.replace(next)
	t.mu.Unlock()
	return errors.Join(err, syncDir(t.dir))
}

// sync persists the current mapping. It also covers what this process wrote
// through an earlier one: a peer that replaced it copied those writes and
// synced the new file before the rename. The caller holds a lease or the
// lifetime lock, so no writer of this process runs meanwhile.
func (t *bucketTable) sync() error {
	if m := t.current(); m != nil {
		if err := unix.Msync(m.data, unix.MS_SYNC); err != nil {
			return err
		}
	}
	t.dirty.Store(false)
	return nil
}

func (t *bucketTable) buildReplacement(path string, capacity uint64, size int64) (*tableMapping, error) {
	file, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE|os.O_TRUNC, 0o600)
	if err != nil {
		return nil, err
	}
	defer func() { _ = file.Close() }()
	if err := file.Truncate(size); err != nil {
		return nil, err
	}
	data, err := unix.Mmap(int(file.Fd()), 0, int(size), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		return nil, err
	}
	next := &tableMapping{data: data, capacity: capacity}
	binary.LittleEndian.PutUint32(data[metaOffMagic:], metaMagic)
	binary.LittleEndian.PutUint32(data[metaOffVersion:], metaVersion)
	binary.LittleEndian.PutUint32(data[metaOffCapacity:], uint32(capacity))
	next.setArena(metaPageSize + capacity*metaSlotSize)
	if old := t.current(); old != nil {
		if err := old.copyTo(next); err != nil {
			_ = unix.Munmap(data)
			return nil, err
		}
	}
	if err := file.Sync(); err != nil {
		_ = unix.Munmap(data)
		return nil, err
	}
	return next, nil
}

func (m *tableMapping) copyTo(next *tableMapping) error {
	arena := next.arena()
	for i := uint64(0); i < m.capacity; i++ {
		slot, state := m.readSlot(i)
		if state != slotLive {
			continue
		}
		if next.used() >= next.capacity*3/4 {
			return unix.ENOSPC
		}
		index, exists := next.probe(fileID{dev: slot.dev, ino: slot.ino})
		if exists {
			return unix.EIO
		}
		if slot.blobLen != 0 {
			blob := m.blob(slot.blobOff, slot.blobLen)
			if blob == nil {
				return unix.EIO
			}
			if arena+uint64(len(blob)) > uint64(len(next.data)) {
				return unix.ENOSPC
			}
			copy(next.data[arena:], blob)
			slot.blobOff = uint32(arena)
			arena += uint64(len(blob))
		}
		next.storeSlot(index, slot)
		next.setUsed(next.used() + 1)
	}
	for _, record := range m.records() {
		if _, err := next.writeRecordSlot(record, &arena); err != nil {
			return err
		}
	}
	next.setArena(arena)
	return nil
}

func syncDir(path string) error {
	dir, err := os.Open(path)
	if err != nil {
		return err
	}
	defer func() { _ = dir.Close() }()
	return dir.Sync()
}
