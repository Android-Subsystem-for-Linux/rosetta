//go:build linux || android

// Package files tracks the mapping resources acknowledged by one executor.
// The caller serializes it with the original systrap syscallThreadMu.
package files

import (
	"container/heap"
	"errors"
	"hash/maphash"
	"os"
	"slices"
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

// ReclaimInterval bounds pending retirement while the address space is quiet.
const ReclaimInterval = 100 * time.Millisecond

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
	file, mode, err := t.capture(fd)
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

// SetHeadroom uses the executor's declared reserve, including all currently
// idle references. Pressure reductions flush pending retirement immediately.
// Samples are hints; actual open/dup errors still decide delivery success.
func (t *Table) SetHeadroom(softLimit, openCount, reserve uint64) {
	previous := t.controller.hard
	headroom := uint64(0)
	total := uint64(t.idle.Len()) + min(softLimit, 1<<31-1)
	if total > openCount && total-openCount > reserve {
		headroom = total - openCount - reserve
	}
	limit := int(min(headroom, 1<<31-1))
	t.controller.setLimit(limit)
	t.refreshPreference(true)
	t.trim()
	if limit < previous && len(t.retired) != 0 {
		t.pressureReclaim = true
	}
}

func (t *Table) NeedsReclaim() bool {
	return (len(t.retired) != 0 && t.pressureReclaim) || len(t.retired) >= min(64, max(1, t.controller.actual.capacity/8)) ||
		(len(t.retired) != 0 && time.Since(t.retiredSince) >= ReclaimInterval)
}

// ReclaimDelay reports whether retired descriptors are waiting for batched
// reclamation and how long until ReclaimInterval elapses for the oldest one.
func (t *Table) ReclaimDelay() (time.Duration, bool) {
	if len(t.retired) == 0 {
		return 0, false
	}
	remaining := ReclaimInterval - time.Since(t.retiredSince)
	if remaining <= 0 {
		return time.Nanosecond, true
	}
	return remaining, true
}

// Reclaim freezes retirement after use has ended; flush ignores the batching
// thresholds. Idle references stay with an idle stub under the same budget and
// pressure: an upstream stub shares the Sentry FD table, so the next guest that
// reuses this executor maps the same sources without another delivery.
func (t *Table) Reclaim(flush bool) (*Update, error) {
	if t.inFlight != nil {
		return nil, unix.EBUSY
	}
	if len(t.retired) == 0 || (!flush && !t.NeedsReclaim()) {
		return nil, nil
	}
	u := t.update()
	t.appendRetired(u)
	return u, nil
}

func (t *Table) appendRetired(u *Update) {
	for id := range t.retired {
		r := t.resources[id]
		if r == nil || r.bytes != 0 || r.busy || r.bootstrap {
			continue
		}
		u.Retired = append(u.Retired, id)
		fd := uint64(r.key.fd)
		replaced := slices.ContainsFunc(u.Upsert, func(binding Binding) bool { return binding.SourceFD == fd })
		if t.bindings[fd] == r && !replaced {
			u.Removed = append(u.Removed, fd)
		}
	}
	slices.Sort(u.Retired)
	slices.Sort(u.Removed)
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

// policy keeps bounded identity metadata only. Borrowing an FD never removes its
// history. LIRS separates frequently reused entries (LIR) from a recency queue
// (HIR); its nonresident stack is bounded independently of actual FD ownership.
type policyEntry struct {
	key            uint64
	resident, lir  bool
	previous, next [3]*policyEntry
	linked         [3]bool
}

// Intrusive lists reuse the bounded entry objects when a shadow misses, so a
// scanning workload does not allocate a new node for every model on every map.
type policyList struct {
	first, last *policyEntry
	count, kind int
}

func (l *policyList) remove(e *policyEntry) {
	k := l.kind
	if !e.linked[k] {
		return
	}
	if e.previous[k] == nil {
		l.first = e.next[k]
	} else {
		e.previous[k].next[k] = e.next[k]
	}
	if e.next[k] == nil {
		l.last = e.previous[k]
	} else {
		e.next[k].previous[k] = e.previous[k]
	}
	e.previous[k], e.next[k], e.linked[k] = nil, nil, false
	l.count--
}

func (l *policyList) front(e *policyEntry) {
	l.remove(e)
	k := l.kind
	e.next[k], e.linked[k] = l.first, true
	if l.first == nil {
		l.last = e
	} else {
		l.first.previous[k] = e
	}
	l.first = e
	l.count++
}

type policy struct {
	capacity, lirCount, residents int
	lirs                          bool
	entries                       map[uint64]*policyEntry
	stack, queue, ghosts          policyList
	free                          []*policyEntry
	changed                       []uint64
}

func newPolicy(capacity int, lirs bool) *policy {
	return &policy{capacity: capacity, lirs: lirs && capacity > 1,
		entries: make(map[uint64]*policyEntry), queue: policyList{kind: 1}, ghosts: policyList{kind: 2}, changed: make([]uint64, 0, 4)}
}

func (p *policy) contains(key uint64) bool {
	entry := p.entries[key]
	return entry != nil && entry.resident
}

func (p *policy) entry(key uint64) *policyEntry {
	var e *policyEntry
	if len(p.free) != 0 {
		e = p.free[len(p.free)-1]
		p.free = p.free[:len(p.free)-1]
		*e = policyEntry{key: key}
	} else {
		e = &policyEntry{key: key}
	}
	p.entries[key] = e
	return e
}

func (p *policy) forget(e *policyEntry) {
	delete(p.entries, e.key)
	p.free = append(p.free, e)
}

func (p *policy) prune() {
	for p.stack.last != nil && !p.stack.last.lir {
		e := p.stack.last
		p.stack.remove(e)
		if !e.resident {
			p.ghosts.remove(e)
			p.forget(e)
		}
	}
	for p.ghosts.count > p.capacity {
		e := p.ghosts.last
		p.ghosts.remove(e)
		p.stack.remove(e)
		p.forget(e)
	}
}

func (p *policy) evict() {
	e := p.queue.last
	p.queue.remove(e)
	e.resident = false
	p.residents--
	p.changed = append(p.changed, e.key)
	if e.linked[0] {
		p.ghosts.front(e)
	} else {
		p.forget(e)
	}
}

func (p *policy) access(key uint64) bool {
	p.changed = p.changed[:0]
	e := p.entries[key]
	hit := e != nil && e.resident
	if p.capacity == 0 {
		return false
	}
	if !p.lirs {
		if hit {
			p.queue.front(e)
			return true
		}
		if p.residents == p.capacity {
			p.evict()
		}
		e = p.entry(key)
		e.resident = true
		p.residents++
		p.changed = append(p.changed, key)
		p.queue.front(e)
		return false
	}
	inStack := e != nil && e.linked[0]
	if e == nil {
		e = p.entry(key)
	}
	if !hit {
		if p.residents == p.capacity {
			p.evict()
		}
		e.resident = true
		p.residents++
		p.changed = append(p.changed, key)
		p.ghosts.remove(e)
	}
	p.stack.front(e)
	if e.lir {
		p.prune()
		return hit
	}
	target := p.capacity - max(1, p.capacity/100)
	if inStack || p.lirCount < target {
		e.lir = true
		p.lirCount++
		p.queue.remove(e)
		if p.lirCount > target {
			old := p.stack.last
			old.lir = false
			p.lirCount--
			p.queue.front(old)
		}
	} else {
		p.queue.front(e)
	}
	p.prune()
	return hit
}

// A large candidate uses deterministic spatial sampling, limiting each shadow
// to 256 resident keys. The selected policy is exact and has no descriptor cap
// other than the executor's current resource headroom.
type shadow struct {
	capacity       int
	shift          uint
	policy         *policy
	requests, hits [128]uint32
}

func newShadow(capacity int, lirs bool) *shadow {
	shift := uint(0)
	for capacity>>shift > 256 {
		shift++
	}
	return &shadow{capacity: capacity, shift: shift, policy: newPolicy(max(1, capacity>>shift), lirs)}
}

func (s *shadow) samples(key uint64) bool { return key&((1<<s.shift)-1) == 0 }

func (s *shadow) access(key uint64, sequence uint64) {
	interval := uint64(64) << s.shift
	epoch := sequence / interval
	if sequence%interval == 0 {
		s.requests[epoch%128], s.hits[epoch%128] = 0, 0
	}
	if s.samples(key) {
		s.requests[epoch%128]++
		if s.policy.access(key) {
			s.hits[epoch%128]++
		}
	}
}

func (s *shadow) score(sequence uint64, window int) (int, int) {
	interval := 64 << s.shift
	epoch := (sequence - 1) / uint64(interval)
	requests, hits := 0, 0
	// Large candidates need a longer observation span to collect evidence;
	// retaining only 8192 global references would make high capacities blind.
	for offset := 0; offset < min(128, max(2, (window+interval-1)/interval)); offset++ {
		index := (epoch - uint64(offset)) % 128
		requests += int(s.requests[index])
		hits += int(s.hits[index])
	}
	if requests == 0 {
		return 0, 0
	}
	return hits * 10000 / requests, requests
}

type controller struct {
	hard, selected       int
	sequence, lastSwitch uint64
	models               []*shadow
	actual               *policy
	history              [8192]uint64
}

func newController(hard int) *controller {
	c := &controller{actual: newPolicy(min(64, hard), false)}
	c.setLimit(hard)
	return c
}

func (c *controller) setLimit(hard int) {
	if hard == c.hard && len(c.models) != 0 {
		return
	}
	old := c.models
	c.models = nil
	capacities := []int{}
	for capacity := min(8, hard); ; capacity = min(hard, capacity*2) {
		capacities = append(capacities, capacity)
		if capacity == hard {
			break
		}
	}
	// A changing native sample must not turn a still-valid, non-power-of-two
	// target into an unsolicited growth/shrink or discard its history.
	if c.actual.capacity > 0 && c.actual.capacity <= hard && !slices.Contains(capacities, c.actual.capacity) {
		capacities = append(capacities, c.actual.capacity)
	}
	for _, capacity := range capacities {
		for _, lirs := range []bool{false, true} {
			if lirs && capacity < 2 {
				continue
			}
			var model *shadow
			for _, candidate := range old {
				if candidate.capacity == capacity && candidate.policy.lirs == lirs {
					model = candidate
					break
				}
			}
			if model == nil {
				model = newShadow(capacity, lirs)
				for i := c.sequence - min(c.sequence, 8192); i < c.sequence; i++ {
					model.access(c.history[i%8192], i)
				}
			}
			c.models = append(c.models, model)
		}
	}
	c.hard = hard
	c.selected = 0
	if c.actual.capacity == 0 && hard != 0 {
		c.actual = newPolicy(min(64, hard), false)
	}
	for i, model := range c.models {
		if model.capacity == c.actual.capacity && model.policy.lirs == c.actual.lirs {
			if c.actual.residents == 0 {
				c.switchTo(i)
			}
			c.selected = i
			return
		}
	}
	// Only a resource ceiling can force a switch without positive reuse evidence.
	for i, model := range c.models {
		if model.capacity == hard {
			c.selected = i
		}
	}
	c.switchTo(c.selected)
}

func (c *controller) switchTo(index int) {
	model := c.models[index]
	c.selected = index
	c.actual = newPolicy(model.capacity, model.policy.lirs)
	for i := c.sequence - min(c.sequence, 8192); i < c.sequence; i++ {
		c.actual.access(c.history[i%8192])
	}
	c.lastSwitch = c.sequence
}

func (c *controller) access(key uint64) bool {
	c.history[c.sequence%8192] = key
	for _, model := range c.models {
		model.access(key, c.sequence)
	}
	c.sequence++
	c.actual.access(key)
	if c.sequence < 128 || c.sequence%64 != 0 {
		return false
	}
	window := min(8192, max(256, 4*c.actual.capacity))
	currentScore, observations := c.models[c.selected].score(c.sequence, window)
	best, bestScore := c.selected, currentScore
	for i, model := range c.models {
		score, count := model.score(c.sequence, window)
		if count < 32 {
			continue
		}
		if score > bestScore || (score == bestScore && model.capacity < c.models[best].capacity) {
			best, bestScore = i, score
		}
	}
	candidate := c.models[best]
	gain := (bestScore - currentScore) * window / 10000
	improve := bestScore-currentScore >= 100 && gain >= 2
	if improve {
		different := 0
		for key, e := range c.actual.entries {
			if e.resident && candidate.samples(key) && !candidate.policy.contains(key) {
				different++
			}
		}
		improve = 4*gain > (different<<candidate.shift)+window/100
	}
	// Zero hits do not distinguish a scan from a loop beyond all models.
	shrink := observations >= 32 && currentScore >= 9000 && bestScore >= currentScore &&
		candidate.capacity < c.actual.capacity && c.sequence-c.lastSwitch >= uint64(window/2)
	if best != c.selected && (improve || shrink) {
		c.switchTo(best)
		return true
	}
	return false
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
