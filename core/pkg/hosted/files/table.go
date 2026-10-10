//go:build linux || android

// Package files tracks the mapping resources acknowledged by one executor.
// The caller serializes it with the original systrap syscallThreadMu.
package files

import (
	"errors"
	"os"
	"slices"

	"github.com/google/btree"
	"github.com/hashicorp/golang-lru/v2/simplelru"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
)

type DescriptorImport struct {
	ID      uint64
	FDIndex uint32
}

type Binding struct {
	SourceFD, DescriptorID uint64
}

// Update owns only the temporary descriptors used by this delivery.
type Update struct {
	BaseRevision, Revision uint64
	Descriptors            []DescriptorImport
	Upsert                 []Binding
	Removed, Retired       []uint64
	Files                  []*os.File
	resource               *resource
}

func (u *Update) Close() {
	for _, file := range u.Files {
		_ = file.Close()
	}
	u.Files = nil
}

type fileKey struct {
	file memmap.File
	fd   int
}

type resource struct {
	key       fileKey
	id        uint64
	mode      int
	bytes     uint64
	busy      bool
	bootstrap bool
}

type mapping struct {
	start, end uint64
	resource   *resource
}

// Table keeps source identity separate from the FD numbers in mmap messages.
// Retaining a File object does not keep its source FD or pages alive.
type Table struct {
	nextID    func() uint64
	revision  uint64
	sources   map[fileKey]*resource
	resources map[uint64]*resource
	bindings  map[uint64]*resource
	mappings  *btree.BTreeG[mapping]
	idle      *simplelru.LRU[uint64, *resource]
	retired   map[uint64]struct{}
	inFlight  *Update
}

func New(seed memmap.File, fd int, id uint64, nextID func() uint64, idleLimit int) (*Table, error) {
	if seed == nil || fd < 0 || id == 0 || nextID == nil {
		return nil, unix.EINVAL
	}
	t := &Table{
		nextID: nextID, sources: make(map[fileKey]*resource), resources: make(map[uint64]*resource),
		bindings: make(map[uint64]*resource), retired: make(map[uint64]struct{}),
		mappings: btree.NewG(8, func(a, b mapping) bool { return a.start < b.start }),
	}
	idle, err := simplelru.NewLRU(idleLimit, t.evicted)
	if err != nil {
		return nil, err
	}
	t.idle = idle
	file, mode, err := t.capture(fd)
	if err != nil {
		return nil, err
	}
	_ = file.Close()
	r := &resource{key: fileKey{seed, fd}, id: id, mode: mode, bootstrap: true}
	t.sources[r.key], t.resources[id], t.bindings[uint64(fd)] = r, r, r
	return t, nil
}

// capture queries permissions on the owned duplicate, never on a borrowed FD
// that could have been replaced between the permission query and duplication.
func (t *Table) capture(fd int) (*os.File, int, error) {
	owned, err := unix.FcntlInt(uintptr(fd), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return nil, 0, err
	}
	file := os.NewFile(uintptr(owned), "mapping-resource")
	flags, err := unix.FcntlInt(file.Fd(), unix.F_GETFL, 0)
	if err != nil {
		_ = file.Close()
		return nil, 0, err
	}
	return file, flags & unix.O_ACCMODE, nil
}

// Prepare reserves a source until FinishMapping, publishing only a new resource
// or an association change. DataFD's original readiness wait belongs to caller.
func (t *Table) Prepare(file memmap.File, fd int, writable bool) (*Update, error) {
	if t.inFlight != nil {
		return nil, unix.EBUSY
	}
	if file == nil || fd < 0 {
		return nil, unix.EBADF
	}
	key := fileKey{file, fd}
	r := t.sources[key]
	var captured *os.File
	if r == nil || (writable && r.mode != unix.O_RDWR) {
		var mode int
		var err error
		captured, mode, err = t.capture(fd)
		if err != nil {
			return nil, err
		}
		if r == nil || r.mode != mode {
			r = &resource{key: key, id: t.nextID(), mode: mode}
			if r.id == 0 {
				_ = captured.Close()
				return nil, unix.EOVERFLOW
			}
		} else {
			_ = captured.Close()
			captured = nil
		}
	}
	t.reserve(r)
	if captured == nil && t.bindings[uint64(fd)] == r {
		return nil, nil
	}
	u := t.update()
	u.resource = r
	u.Upsert = []Binding{{uint64(fd), r.id}}
	if captured != nil {
		u.Files = []*os.File{captured}
		u.Descriptors = []DescriptorImport{{r.id, 0}}
	}
	return u, nil
}

func (t *Table) update() *Update {
	u := &Update{BaseRevision: t.revision, Revision: t.revision + 1,
		Descriptors: []DescriptorImport{}, Upsert: []Binding{}, Removed: []uint64{},
		Retired: []uint64{}, Files: []*os.File{}}
	t.inFlight = u
	return u
}

// Confirm advances only the exact prepared batch after its remote commit.
func (t *Table) Confirm(u *Update, revision uint64) error {
	if t.inFlight != u || revision != u.Revision || u.BaseRevision != t.revision {
		return errors.New("mapping resources: acknowledgement mismatch")
	}
	for _, id := range u.Retired {
		if r := t.resources[id]; r != nil && (r.bytes != 0 || r.busy || r.bootstrap) {
			return errors.New("mapping resources: retiring a live resource")
		}
	}
	if r := u.resource; r != nil {
		old := t.sources[r.key]
		t.resources[r.id], t.sources[r.key] = r, r
		if old != nil && old != r {
			t.makeIdle(old)
		}
	}
	for _, binding := range u.Upsert {
		t.bindings[binding.SourceFD] = t.resources[binding.DescriptorID]
	}
	for _, fd := range u.Removed {
		delete(t.bindings, fd)
	}
	for _, id := range u.Retired {
		r := t.resources[id]
		if r == nil {
			continue
		}
		t.idle.Remove(id)
		if t.sources[r.key] == r {
			delete(t.sources, r.key)
		}
		delete(t.resources, id)
		delete(t.retired, id)
	}
	t.revision = revision
	t.inFlight = nil
	return nil
}

func (t *Table) reserve(r *resource) {
	r.busy = true
	delete(t.retired, r.id)
	// Remove also invokes the library callback. busy prevents a borrowed
	// descriptor from being mistaken for an actual capacity eviction.
	t.idle.Remove(r.id)
}

func (t *Table) BeginMapping(sourceFD uint64) error {
	r := t.bindings[sourceFD]
	if r == nil {
		return unix.EBADF
	}
	t.reserve(r)
	return nil
}

// FinishMapping changes mapping references only after a successful syscall.
func (t *Table) FinishMapping(start, length, sourceFD uint64, anonymous, success bool) {
	var r *resource
	if !anonymous {
		r = t.bindings[sourceFD]
	}
	if success {
		t.removeRange(start, length)
		if r != nil {
			r.bytes += length
			t.insertMapping(mapping{start, start + length, r})
		}
	}
	if r != nil {
		r.busy = false
		t.makeIdle(r)
	}
}

// Adjacent mappings of the same resource need only one ownership interval.
// File offsets and permissions are irrelevant to this reference accounting.
func (t *Table) insertMapping(m mapping) {
	var left, right mapping
	t.mappings.DescendLessOrEqual(mapping{start: m.start}, func(candidate mapping) bool {
		left = candidate
		return false
	})
	if left.end == m.start && left.resource == m.resource {
		t.mappings.Delete(left)
		m.start = left.start
	}
	t.mappings.AscendGreaterOrEqual(mapping{start: m.end}, func(candidate mapping) bool {
		right = candidate
		return false
	})
	if right.start == m.end && right.resource == m.resource {
		t.mappings.Delete(right)
		m.end = right.end
	}
	t.mappings.ReplaceOrInsert(m)
}

func (t *Table) Unmap(start, length uint64) { t.removeRange(start, length) }

func (t *Table) removeRange(start, length uint64) {
	if length == 0 {
		return
	}
	end := start + length
	if end < start {
		end = ^uint64(0)
	}
	first := start
	t.mappings.DescendLessOrEqual(mapping{start: start}, func(m mapping) bool {
		if m.end > start {
			first = m.start
		}
		return false
	})
	var overlapping []mapping
	t.mappings.AscendRange(mapping{start: first}, mapping{start: end}, func(m mapping) bool {
		overlapping = append(overlapping, m)
		return true
	})
	for _, m := range overlapping {
		lo, hi := max(start, m.start), min(end, m.end)
		if lo >= hi {
			continue
		}
		t.mappings.Delete(m)
		m.resource.bytes -= hi - lo
		if m.start < lo {
			t.mappings.ReplaceOrInsert(mapping{m.start, lo, m.resource})
		}
		if hi < m.end {
			t.mappings.ReplaceOrInsert(mapping{hi, m.end, m.resource})
		}
		t.makeIdle(m.resource)
	}
}

func (t *Table) makeIdle(r *resource) {
	if r.bytes != 0 || r.busy || r.bootstrap {
		return
	}
	if t.sources[r.key] != r {
		t.idle.Remove(r.id)
		t.retired[r.id] = struct{}{}
		return
	}
	t.idle.Add(r.id, r)
}

func (t *Table) evicted(id uint64, r *resource) {
	if r.bytes == 0 && !r.busy && !r.bootstrap {
		t.retired[id] = struct{}{}
	}
}

func (t *Table) NeedsReclaim() bool { return len(t.retired) != 0 }

// Reclaim freezes retirement after use has ended. Release additionally drains
// all non-bootstrap idle references instead of keeping them in an idle stub.
func (t *Table) Reclaim(release bool) (*Update, error) {
	if t.inFlight != nil {
		return nil, unix.EBUSY
	}
	if release {
		t.idle.Purge()
		for id, r := range t.resources {
			if !r.bootstrap && r.bytes == 0 && !r.busy {
				t.retired[id] = struct{}{}
			}
		}
	}
	if len(t.retired) == 0 {
		return nil, nil
	}
	u := t.update()
	for id := range t.retired {
		r := t.resources[id]
		if r == nil || r.bytes != 0 || r.busy || r.bootstrap {
			continue
		}
		u.Retired = append(u.Retired, id)
		fd := uint64(r.key.fd)
		if t.bindings[fd] == r {
			u.Removed = append(u.Removed, fd)
		}
	}
	slices.Sort(u.Retired)
	slices.Sort(u.Removed)
	return u, nil
}

func (t *Table) Close() {
	if t.inFlight != nil {
		t.inFlight.Close()
		t.inFlight = nil
	}
	t.idle.Purge()
	clear(t.sources)
	clear(t.resources)
	clear(t.bindings)
	clear(t.retired)
	t.mappings.Clear(false)
}
