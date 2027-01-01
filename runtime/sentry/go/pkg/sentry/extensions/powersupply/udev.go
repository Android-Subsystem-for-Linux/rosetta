//go:build linux || android

package powersupply

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// UdevEntries builds initial /run/udev/data/+power_supply:<name> entries for
// all currently present power supplies.
func (h *Hub) UdevEntries() map[string]string {
	if h == nil {
		return nil
	}
	h.mu.RLock()
	defer h.mu.RUnlock()
	return h.udevEntriesLocked()
}

func (h *Hub) udevEntriesLocked() map[string]string {
	entries := make(map[string]string, len(h.nodes))
	for _, node := range h.nodes {
		entries[udevKeyPrefix+node.name] = formatUdevData(node)
	}
	return entries
}

func (h *Hub) syncUdevEntry(creds *auth.Credentials, mns *vfs.MountNamespace, name, content string, remove bool) {
	if h.kernel == nil || creds == nil || mns == nil {
		return
	}
	hostdev.SyncUdevEntry(
		h.kernel.SupervisorContext(),
		h.kernel,
		creds,
		mns,
		udevKeyPrefix+name,
		content,
		nil,
		remove,
	)
}

func (h *Hub) broadcastUevent(action string, node *supplyNode) {
	if h.kernel == nil || node == nil {
		return
	}
	hostdev.BroadcastUevent(h.kernel.SupervisorContext(), h.kernel.RootNetworkNamespace(), hostdev.UeventSpec{
		Action:    action,
		DevPath:   sysPowerSupplyPath + "/" + node.name,
		Subsystem: "power_supply",
		DevType:   "power_supply",
		Seqnum:    h.nextSeqnum.Add(1),
		Extra:     node.ueventExtra(),
		UdevExtra: udevExtraProps(node),
	})
}
