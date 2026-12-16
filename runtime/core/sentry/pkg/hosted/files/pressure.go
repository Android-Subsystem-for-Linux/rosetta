//go:build linux || android

package files

import (
	"slices"
	"time"

	"golang.org/x/sys/unix"
)

// ReclaimInterval bounds pending retirement while the address space is quiet.
const ReclaimInterval = 100 * time.Millisecond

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
