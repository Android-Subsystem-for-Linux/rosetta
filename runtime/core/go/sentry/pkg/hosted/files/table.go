//go:build linux || android

// Package files tracks the mapping resources acknowledged by one executor.
// The caller serializes it with the asl AddressSpace mappingMu.
package files

import (
	"container/heap"
	"errors"
	"hash/maphash"
	"os"
	"time"

	"github.com/google/btree"
	"github.com/hashicorp/golang-lru/v2/simplelru"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
)

type DescriptorImport struct {
	ID      uint64
	FDIndex uint32
	Kind    uint32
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
	key         fileKey
	id          uint64
	mode        int
	bytes       uint64
	busy        bool
	bootstrap   bool
	fingerprint uint64
	idleTick    uint64
	heapIndex   int
	idleNext    *resource
}

type mapping struct {
	start, end uint64
	resource   *resource
}

// Table keeps source identity separate from the FD numbers in mmap messages.
// Retaining a File object does not keep its source FD or pages alive.
type Table struct {
	nextID          func() uint64
	revision        uint64
	sources         map[fileKey]*resource
	resources       map[uint64]*resource
	bindings        map[uint64]*resource
	mappings        *btree.BTreeG[mapping]
	idle            *simplelru.LRU[uint64, *resource]
	retired         map[uint64]struct{}
	inFlight        *Update
	controller      *controller
	seed            maphash.Seed
	idleTick        uint64
	idleKeys        map[uint64]*resource
	nonpreferred    nonpreferred
	retiredSince    time.Time
	pressureReclaim bool
}

func New(seed memmap.File, fd int, id uint64, nextID func() uint64, idleCeiling int) (*Table, error) {
	if seed == nil || fd < 0 || id == 0 || nextID == nil || (idleCeiling < 0 || idleCeiling > 1<<31-1) {
		return nil, unix.EINVAL
	}
	t := &Table{
		nextID: nextID, sources: make(map[fileKey]*resource), resources: make(map[uint64]*resource),
		bindings: make(map[uint64]*resource), retired: make(map[uint64]struct{}),
		mappings:   btree.NewG(8, func(a, b mapping) bool { return a.start < b.start }),
		controller: newController(idleCeiling), seed: maphash.MakeSeed(), idleKeys: make(map[uint64]*resource),
	}
	idle, err := simplelru.NewLRU(t.controller.actual.capacity+1, t.evicted)
	if err != nil {
		return nil, err
	}
	t.idle = idle
	file, mode, err := capture(fd)
	if err != nil {
		return nil, err
	}
	_ = file.Close()
	r := &resource{key: fileKey{seed, fd}, id: id, mode: mode, bootstrap: true, heapIndex: -1}
	t.sources[r.key], t.resources[id], t.bindings[uint64(fd)] = r, r, r
	return t, nil
}

// capture queries permissions on the owned duplicate, never on a borrowed FD
// that could have been replaced between the permission query and duplication.
func capture(fd int) (*os.File, int, error) {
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
		captured, mode, err = capture(fd)
		if err != nil {
			return nil, err
		}
		if r == nil || r.mode != mode {
			r = &resource{key: key, id: t.nextID(), mode: mode, fingerprint: maphash.Comparable(t.seed, key), heapIndex: -1}
			if r.id == 0 {
				_ = captured.Close()
				return nil, unix.EOVERFLOW
			}
		} else {
			_ = captured.Close()
			captured = nil
		}
	}
	wasActive := r.bytes != 0 || r.bootstrap
	t.reserve(r)
	if !wasActive {
		switched := t.controller.access(r.fingerprint)
		t.refreshPreference(switched)
		t.trim()
	}
	if captured == nil && t.bindings[uint64(fd)] == r {
		return nil, nil
	}
	u := t.update()
	u.resource = r
	u.Upsert = []Binding{{uint64(fd), r.id}}
	if captured != nil {
		u.Files = []*os.File{captured}
		var kind uint32
		if typed, ok := file.(interface{ MappingResourceKind() uint32 }); ok {
			kind = typed.MappingResourceKind()
		}
		u.Descriptors = []DescriptorImport{{ID: r.id, FDIndex: 0, Kind: kind}}
	}
	if old := t.sources[key]; old != nil && old != r && old.bytes == 0 && !old.busy && !old.bootstrap {
		t.idle.Remove(old.id)
		t.markRetired(old.id)
	}
	t.appendRetired(u)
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
	if len(t.retired) == 0 {
		t.retiredSince = time.Time{}
		t.pressureReclaim = false
	}
	t.revision = revision
	t.inFlight = nil
	return nil
}

func (t *Table) reserve(r *resource) {
	r.busy = true
	delete(t.retired, r.id)
	if len(t.retired) == 0 {
		t.retiredSince = time.Time{}
		t.pressureReclaim = false
	}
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
		t.markRetired(r.id)
		return
	}
	if noCache, ok := r.key.file.(interface{ NoIdleCache() bool }); ok && noCache.NoIdleCache() {
		t.idle.Remove(r.id)
		t.markRetired(r.id)
		t.pressureReclaim = true
		return
	}
	if t.idle.Contains(r.id) {
		return
	}
	t.idleTick++
	r.idleTick = t.idleTick
	r.idleNext = t.idleKeys[r.fingerprint]
	t.idleKeys[r.fingerprint] = r
	if !t.controller.actual.contains(r.fingerprint) {
		heap.Push(&t.nonpreferred, r)
	}
	t.idle.Add(r.id, r)
	t.trim()
}

func (t *Table) evicted(id uint64, r *resource) {
	if r.heapIndex >= 0 {
		heap.Remove(&t.nonpreferred, r.heapIndex)
	}
	// Fingerprint collisions affect policy statistics, never resource identity.
	if t.idleKeys[r.fingerprint] == r {
		if r.idleNext == nil {
			delete(t.idleKeys, r.fingerprint)
		} else {
			t.idleKeys[r.fingerprint] = r.idleNext
		}
	} else {
		for candidate := t.idleKeys[r.fingerprint]; candidate != nil; candidate = candidate.idleNext {
			if candidate.idleNext == r {
				candidate.idleNext = r.idleNext
				break
			}
		}
	}
	r.idleNext = nil
	if r.bytes == 0 && !r.busy && !r.bootstrap {
		t.markRetired(id)
	}
}

func (t *Table) markRetired(id uint64) {
	if len(t.retired) == 0 {
		t.retiredSince = time.Now()
	}
	t.retired[id] = struct{}{}
}

func (t *Table) trim() {
	budget := t.controller.actual.capacity
	for t.idle.Len() > budget {
		if len(t.nonpreferred) != 0 {
			t.idle.Remove(t.nonpreferred[0].id)
		} else {
			t.idle.RemoveOldest()
		}
	}
	t.idle.Resize(budget + 1)
}

func (t *Table) refreshPreference(all bool) {
	keys := t.controller.actual.changed
	if all {
		keys = make([]uint64, 0, len(t.idleKeys))
		for key := range t.idleKeys {
			keys = append(keys, key)
		}
	}
	for _, key := range keys {
		preferred := t.controller.actual.contains(key)
		for r := t.idleKeys[key]; r != nil; r = r.idleNext {
			if preferred && r.heapIndex >= 0 {
				heap.Remove(&t.nonpreferred, r.heapIndex)
			}
			if !preferred && r.heapIndex < 0 {
				heap.Push(&t.nonpreferred, r)
			}
		}
	}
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

// nonpreferred is the oldest idle resource outside the selected retention set.
// Its heap avoids scanning the idle table on every capacity eviction.
type nonpreferred []*resource

func (h nonpreferred) Len() int           { return len(h) }
func (h nonpreferred) Less(i, j int) bool { return h[i].idleTick < h[j].idleTick }
func (h nonpreferred) Swap(i, j int)      { h[i], h[j] = h[j], h[i]; h[i].heapIndex, h[j].heapIndex = i, j }
func (h *nonpreferred) Push(value any) {
	r := value.(*resource)
	r.heapIndex = len(*h)
	*h = append(*h, r)
}
func (h *nonpreferred) Pop() any {
	old := *h
	r := old[len(old)-1]
	old[len(old)-1] = nil
	*h = old[:len(old)-1]
	r.heapIndex = -1
	return r
}
