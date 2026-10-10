package cache

type DirectoryEntry struct {
	Group, Key string
	Length     uint64
}
type Ledger struct {
	Revision  uint64
	Available bool
	Entries   []DirectoryEntry
}
type Delta struct {
	BaseRevision, Revision uint64
	Available              bool
	Upsert                 []DirectoryEntry
	Removed                []Key
}
type directoryValue struct {
	length  uint64
	present bool
}
type directoryChange struct {
	before, after directoryValue
}

// Feed is a connection-owned stream of net directory changes. Its state is
// protected by Store.directoryMu, so Ledger and subsequent changes share one
// boundary. It owns no RPC, connection, timer or persistence.
type Feed struct {
	store     *Store
	wake      chan struct{}
	base      uint64
	available bool
	changes   map[Key]directoryChange
	inFlight  *Delta
	ready     bool
	closed    bool
}

func (f *Feed) notify() {
	select {
	case f.wake <- struct{}{}:
	default:
	}
}
func (f *Feed) Changed() <-chan struct{} { return f.wake }

// Ledger establishes a new baseline, invalidating any older in-flight reply.
func (f *Feed) Ledger() Ledger {
	f.store.directoryMu.Lock()
	defer f.store.directoryMu.Unlock()
	ledger := f.store.ledger()
	f.base = ledger.Revision
	f.available = ledger.Available
	clear(f.changes)
	f.inFlight = nil
	f.ready = false
	return ledger
}

// Activate is called only after the complete Ledger reply was sent.
func (f *Feed) Activate(revision uint64) {
	f.store.directoryMu.Lock()
	defer f.store.directoryMu.Unlock()
	if !f.closed && f.base == revision && f.inFlight == nil {
		f.ready = true
		f.notify()
	}
}
func (f *Feed) Next() *Delta {
	f.store.directoryMu.Lock()
	defer f.store.directoryMu.Unlock()
	if f.closed || !f.ready {
		return nil
	}
	if f.inFlight != nil {
		return f.inFlight
	}
	if f.base == f.store.revision || (len(f.changes) == 0 && f.available == f.store.available) {
		return nil
	}
	delta := &Delta{BaseRevision: f.base, Revision: f.store.revision,
		Available: f.store.available, Upsert: []DirectoryEntry{}, Removed: []Key{}}
	for key, change := range f.changes {
		if change.after.present {
			delta.Upsert = append(delta.Upsert, DirectoryEntry{key.Group, key.Key, change.after.length})
		} else {
			delta.Removed = append(delta.Removed, key)
		}
	}
	clear(f.changes)
	f.base = delta.Revision
	f.available = delta.Available
	f.inFlight = delta
	return delta
}
func (f *Feed) Acknowledge(delta *Delta, revision uint64) {
	f.store.directoryMu.Lock()
	defer f.store.directoryMu.Unlock()
	if f.inFlight == delta && revision >= delta.Revision {
		f.inFlight = nil
		f.notify()
	}
}

// Pause suspends updates until the receiver requests a new Ledger baseline.
func (f *Feed) Pause(delta *Delta) {
	f.store.directoryMu.Lock()
	defer f.store.directoryMu.Unlock()
	if f.inFlight == delta {
		f.ready = false
	}
}
func (f *Feed) Close() {
	f.store.directoryMu.Lock()
	defer f.store.directoryMu.Unlock()
	delete(f.store.feeds, f)
	f.closed = true
	f.changes = nil
	f.inFlight = nil
	f.notify()
}
