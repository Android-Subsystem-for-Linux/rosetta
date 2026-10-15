package ntsync

import (
	"sync/atomic"

	"gvisor.dev/gvisor/pkg/context"
)

// waitQueue is an intrusive FIFO. Its owner supplies the object/instance lock;
// entries are allocated together with the request, without per-object nodes.
type waitQueue struct{ first, last *waitEntry }

type waitEntry struct {
	previous, next *waitEntry
	object         *objectFD
	request        *waitRequest
	index          int32
}

func (q *waitQueue) append(entry *waitEntry) {
	entry.previous = q.last
	if q.last != nil {
		q.last.next = entry
	} else {
		q.first = entry
	}
	q.last = entry
}

func (q *waitQueue) remove(entry *waitEntry) {
	if entry.previous != nil {
		entry.previous.next = entry.next
	} else {
		q.first = entry.next
	}
	if entry.next != nil {
		entry.next.previous = entry.previous
	} else {
		q.last = entry.previous
	}
	entry.previous, entry.next = nil, nil
}

// waitRequest has one atomic winner across all queues. The winning object lock
// protects abandoned until dequeue has synchronized with every possible winner.
type waitRequest struct {
	instance  *instanceFD
	owner     uint32
	count     int
	all       bool
	entries   []waitEntry
	index     atomic.Int32
	abandoned bool
	wake      chan struct{}
}

func (q *waitRequest) releaseObjects(ctx context.Context) {
	for i := range q.entries {
		if object := q.entries[i].object; object != nil {
			object.file.DecRef(ctx)
		}
	}
}

func (q *waitRequest) enqueue() {
	if q.all {
		q.instance.allMu.Lock()
		for i := 0; i < q.count; i++ {
			entry := &q.entries[i]
			entry.object.allHint.Add(1)
			entry.object.allWaiters.append(entry)
		}
		if len(q.entries) > q.count {
			entry := &q.entries[q.count]
			entry.object.lockForAll()
			entry.object.anyWaiters.append(entry)
			entry.object.unlockForAll()
		}
		q.tryAll(nil)
		q.instance.allMu.Unlock()
	} else {
		for i := range q.entries {
			entry := &q.entries[i]
			all := entry.object.lockOperation()
			entry.object.anyWaiters.append(entry)
			entry.object.unlockOperation(all)
		}
	}
	// Normal objects precede alert on initial acquisition, even when the same
	// object is present at several WAIT_ANY indices.
	start := 0
	if q.all {
		start = q.count
	}
	for i := start; i < len(q.entries) && q.index.Load() == -1; i++ {
		object := q.entries[i].object
		all := object.lockOperation()
		object.wakeAny()
		object.unlockOperation(all)
	}
}

// tryAll runs with instance.allMu held; triggering is already owned by allMu.
func (q *waitRequest) tryAll(triggering *objectFD) {
	for i := 0; i < q.count; i++ {
		object := q.entries[i].object
		if object != triggering {
			object.lockForAll()
		}
	}
	ready := true
	for i := 0; i < q.count; i++ {
		if !q.entries[i].object.ready(q.owner) {
			ready = false
			break
		}
	}
	if ready && q.index.CompareAndSwap(-1, 0) {
		for i := 0; i < q.count; i++ {
			if q.entries[i].object.acquire(q.owner) {
				q.abandoned = true
			}
		}
		q.wake <- struct{}{}
	}
	for i := 0; i < q.count; i++ {
		object := q.entries[i].object
		if object != triggering {
			object.unlockForAll()
		}
	}
}

func (q *waitRequest) dequeue() {
	start := 0
	if q.all {
		q.instance.allMu.Lock()
		for i := 0; i < q.count; i++ {
			entry := &q.entries[i]
			entry.object.allWaiters.remove(entry)
			entry.object.allHint.Add(-1)
		}
		q.instance.allMu.Unlock()
		start = q.count
	}
	for i := start; i < len(q.entries); i++ {
		entry := &q.entries[i]
		all := entry.object.lockOperation()
		entry.object.anyWaiters.remove(entry)
		entry.object.unlockOperation(all)
	}
}
