//go:build arm64

package systrap

import (
	"strings"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

// idleProcessName is the Linux idle-task name without a CPU suffix: an
// executor is not tied to a CPU.
const idleProcessName = "swapper"

type processGroupName struct {
	id   uint64
	name string
}

var _ platform.ProcessNameObserver = (*subprocess)(nil)

// RegisterProcessName retains the first group as the address space's
// representative. CLONE_VM/vfork children do not displace that group.
func (s *subprocess) RegisterProcessName(groupID uint64, name string) {
	if s.host != nil {
		s.host.updateProcessName(groupID, name, false)
	}
}

// SetProcessName updates a group leader's comm, not a guest thread name.
func (s *subprocess) SetProcessName(groupID uint64, name string) {
	if s.host != nil {
		s.host.updateProcessName(groupID, name, true)
	}
}

// RemoveProcessName is called before the task drops its live MM reference.
func (s *subprocess) RemoveProcessName(groupID uint64) {
	h := s.host
	if h == nil {
		return
	}
	h.nameMu.Lock()
	defer h.nameMu.Unlock()
	for i, group := range h.nameGroups {
		if group.id != groupID {
			continue
		}
		copy(h.nameGroups[i:], h.nameGroups[i+1:])
		h.nameGroups[len(h.nameGroups)-1] = processGroupName{}
		h.nameGroups = h.nameGroups[:len(h.nameGroups)-1]
		if i == 0 && len(h.nameGroups) > 0 {
			h.setDesiredNameLocked(h.nameGroups[0].name)
		}
		return
	}
	// With no remaining group, keep the last title until actual idle.
}

func (h *stubSession) updateProcessName(groupID uint64, name string, replace bool) {
	if end := strings.IndexByte(name, 0); end >= 0 {
		name = name[:end]
	}
	if len(name) >= linux.TASK_COMM_LEN {
		name = name[:linux.TASK_COMM_LEN-1]
	}
	h.nameMu.Lock()
	defer h.nameMu.Unlock()
	for i, group := range h.nameGroups {
		if group.id != groupID {
			continue
		}
		if replace {
			h.nameGroups[i].name = name
			if i == 0 {
				h.setDesiredNameLocked(name)
			}
		}
		return
	}
	h.nameGroups = append(h.nameGroups, processGroupName{id: groupID, name: name})
	if len(h.nameGroups) == 1 {
		h.setDesiredNameLocked(name)
	}
}

func (h *stubSession) setDesiredNameLocked(name string) {
	if h.desiredName == name {
		return
	}
	h.desiredName = name
	select {
	case h.nameWake <- struct{}{}:
	default:
	}
}

func (h *stubSession) resetProcessName() {
	h.nameMu.Lock()
	defer h.nameMu.Unlock()
	clear(h.nameGroups)
	h.nameGroups = h.nameGroups[:0]
	h.setDesiredNameLocked(idleProcessName)
}
