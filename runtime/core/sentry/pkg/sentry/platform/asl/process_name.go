//go:build arm64

package asl

import (
	"strings"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

const idleProcessName = "swapper"

type processGroupName struct {
	id   uint64
	name string
}

var _ platform.ProcessNameObserver = (*AddressSpace)(nil)

// RegisterProcessName retains the first group as the address space's
// representative; CLONE_VM/vfork children do not displace it.
func (as *AddressSpace) RegisterProcessName(groupID uint64, name string) {
	as.updateProcessName(groupID, name, false)
}

// SetProcessName updates a group leader's comm, not a guest thread name.
func (as *AddressSpace) SetProcessName(groupID uint64, name string) {
	as.updateProcessName(groupID, name, true)
}

// RemoveProcessName is called before the task drops its live MM reference.
func (as *AddressSpace) RemoveProcessName(groupID uint64) {
	as.nameMu.Lock()
	defer as.nameMu.Unlock()
	for i, group := range as.nameGroups {
		if group.id != groupID {
			continue
		}
		copy(as.nameGroups[i:], as.nameGroups[i+1:])
		as.nameGroups[len(as.nameGroups)-1] = processGroupName{}
		as.nameGroups = as.nameGroups[:len(as.nameGroups)-1]
		if i == 0 && len(as.nameGroups) > 0 {
			as.setDesiredNameLocked(as.nameGroups[0].name)
		}
		return
	}
}

func (as *AddressSpace) updateProcessName(groupID uint64, name string, replace bool) {
	if end := strings.IndexByte(name, 0); end >= 0 {
		name = name[:end]
	}
	if len(name) >= linux.TASK_COMM_LEN {
		name = name[:linux.TASK_COMM_LEN-1]
	}
	as.nameMu.Lock()
	defer as.nameMu.Unlock()
	for i, group := range as.nameGroups {
		if group.id != groupID {
			continue
		}
		if replace {
			as.nameGroups[i].name = name
			if i == 0 {
				as.setDesiredNameLocked(name)
			}
		}
		return
	}
	as.nameGroups = append(as.nameGroups, processGroupName{id: groupID, name: name})
	if len(as.nameGroups) == 1 {
		as.setDesiredNameLocked(name)
	}
}

func (as *AddressSpace) setDesiredNameLocked(name string) {
	if as.desiredName == name {
		return
	}
	as.desiredName = name
	select {
	case as.nameWake <- struct{}{}:
	default:
	}
}

func (as *AddressSpace) resetProcessName() {
	as.nameMu.Lock()
	defer as.nameMu.Unlock()
	clear(as.nameGroups)
	as.nameGroups = as.nameGroups[:0]
	as.setDesiredNameLocked(idleProcessName)
}
