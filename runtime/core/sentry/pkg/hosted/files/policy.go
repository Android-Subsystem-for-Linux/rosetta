//go:build linux || android

package files

import "slices"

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
	return &policy{
		capacity: capacity, lirs: lirs && capacity > 1,
		entries: make(map[uint64]*policyEntry), queue: policyList{kind: 1}, ghosts: policyList{kind: 2}, changed: make([]uint64, 0, 4),
	}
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
	for offset := range min(128, max(2, (window+interval-1)/interval)) {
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
