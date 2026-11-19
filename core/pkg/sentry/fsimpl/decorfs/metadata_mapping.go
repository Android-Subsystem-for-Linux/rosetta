//go:build linux || android

package decorfs

import (
	"encoding/binary"
	"errors"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"

	"golang.org/x/sys/unix"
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

	mu      sync.Mutex
	mapping atomic.Pointer[tableMapping]
	absent  atomic.Bool
}

func newBucketTable(dir string, index uint8, state *stateFile) *bucketTable {
	return &bucketTable{dir: dir, path: filepath.Join(dir, "m"), index: index, state: state}
}

func (t *bucketTable) current() *tableMapping { return t.mapping.Load() }

// Access to mapped bytes is bounded by the bucket lease (or exclusive
// namespace lease). A change of generation therefore drains all prior users.
func (t *bucketTable) replace(next *tableMapping) error {
	if old := t.mapping.Swap(next); old != nil {
		return unix.Munmap(old.data)
	}
	return nil
}

func (t *bucketTable) close() error {
	return t.replace(nil)
}

func (t *bucketTable) attach() error {
	generation := t.state.generation(t.index)
	m := t.current()
	if m != nil && m.generation == generation {
		return nil
	}
	if m == nil && t.absent.Load() && generation == 0 && !t.state.created(t.index) {
		return nil
	}
	// Shared lease holders can be the first to attach to the same generation.
	t.mu.Lock()
	defer t.mu.Unlock()
	if m := t.current(); m != nil && m.generation == generation {
		return nil
	}
	next, err := t.open()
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
	// The exclusive lease excludes remapping until rename succeeds or the
	// writer exits. In either case readers reopen the authoritative path.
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
	return errors.Join(t.replace(next), syncDir(t.dir))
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
