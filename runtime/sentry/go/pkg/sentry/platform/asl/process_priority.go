//go:build arm64

package asl

import (
	"slices"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

const maxHostNice = 19

type processGroupPriority struct {
	id   uint64
	nice int
}

var _ platform.ProcessPriorityObserver = (*AddressSpace)(nil)

// demotionNice maps a guest Linux scheduling policy and niceness onto a
// non-negative host demotion offset in [0, maxHostNice] (strictly demote-only).
func demotionNice(scheduler uint, niceness int) int {
	switch scheduler {
	case linux.SCHED_IDLE:
		return maxHostNice
	case linux.SCHED_BATCH:
		return min(max(niceness, 5), maxHostNice)
	default:
		return min(max(niceness, 0), maxHostNice)
	}
}

func (as *AddressSpace) baseNice() int {
	if as.platform == nil {
		return 0
	}
	return min(as.platform.threadPriority, maxHostNice)
}

// RegisterProcessPriority records a thread group's initial demotion offset
// without overwriting an already-registered group.
func (as *AddressSpace) RegisterProcessPriority(groupID uint64, scheduler uint, niceness int) {
	as.updateProcessPriority(groupID, demotionNice(scheduler, niceness), false)
}

// SetProcessPriority records or updates a thread group's demotion offset.
func (as *AddressSpace) SetProcessPriority(groupID uint64, scheduler uint, niceness int) {
	as.updateProcessPriority(groupID, demotionNice(scheduler, niceness), true)
}

// RemoveProcessPriority removes an exiting or exec'd thread group and
// recomputes the remaining groups' effective host nice.
func (as *AddressSpace) RemoveProcessPriority(groupID uint64) {
	as.priorityMu.Lock()
	defer as.priorityMu.Unlock()
	for i, group := range as.priorityGroups {
		if group.id != groupID {
			continue
		}
		as.priorityGroups = slices.Delete(as.priorityGroups, i, i+1)
		as.recomputeDesiredNiceLocked()
		return
	}
}

func (as *AddressSpace) updateProcessPriority(groupID uint64, demotion int, replace bool) {
	as.priorityMu.Lock()
	defer as.priorityMu.Unlock()
	for i, group := range as.priorityGroups {
		if group.id != groupID {
			continue
		}
		if replace && group.nice != demotion {
			as.priorityGroups[i].nice = demotion
			as.recomputeDesiredNiceLocked()
		}
		return
	}
	as.priorityGroups = append(as.priorityGroups, processGroupPriority{id: groupID, nice: demotion})
	as.recomputeDesiredNiceLocked()
}

// recomputeDesiredNiceLocked picks the minimum demotion offset (highest
// priority) across all active thread groups sharing this AddressSpace so a
// short-lived low-priority CLONE_VM/vfork child cannot demote its parent.
func (as *AddressSpace) recomputeDesiredNiceLocked() {
	if len(as.priorityGroups) == 0 {
		return
	}
	minDemotion := as.priorityGroups[0].nice
	for _, group := range as.priorityGroups[1:] {
		if group.nice < minDemotion {
			minDemotion = group.nice
		}
	}
	as.setDesiredNiceLocked(min(maxHostNice, as.baseNice()+minDemotion))
}

func (as *AddressSpace) setDesiredNiceLocked(nice int) {
	if as.desiredNice == nice {
		return
	}
	as.desiredNice = nice
	select {
	case as.priorityWake <- struct{}{}:
	default:
	}
}

func (as *AddressSpace) resetProcessPriority() {
	as.priorityMu.Lock()
	defer as.priorityMu.Unlock()
	clear(as.priorityGroups)
	as.priorityGroups = as.priorityGroups[:0]
	as.setDesiredNiceLocked(as.baseNice())
}
