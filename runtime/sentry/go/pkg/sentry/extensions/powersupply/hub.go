//go:build linux || android

package powersupply

import (
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const telemetryUeventInterval = 30 * time.Second

type udevSyncOp struct {
	name    string
	content string
	remove  bool
}

type ueventOp struct {
	action string
	node   *supplyNode
}

// Hub owns the container-wide virtual /sys/class/power_supply state,
// /run/udev/data/+power_supply:* synchronization, and NETLINK_KOBJECT_UEVENT
// notifications driven by host snapshots.
type Hub struct {
	kernel *kernel.Kernel

	// applyMu serializes state diffs, /run/udev updates, uevent broadcasts,
	// Checkpoint isolation (LockForCheckpoint), and Close().
	// Lock order: applyMu -> mu (never acquire applyMu while holding mu).
	applyMu sync.Mutex

	mu        sync.RWMutex
	rootCreds *auth.Credentials
	nodes     map[string]*supplyNode
	mnsList   []*vfs.MountNamespace
	nextGen   uint64

	// started and lastTelemetryUevent are accessed exclusively under applyMu.
	started             bool
	lastTelemetryUevent map[string]time.Time

	nextSeqnum atomic.Uint64
	closed     atomic.Bool
}

// NewHub creates a power_supply Hub seeded with initial so sysfs and /run/udev
// already reflect host power state before guest init starts.
func NewHub(k *kernel.Kernel, initial Snapshot) *Hub {
	h := &Hub{
		kernel:              k,
		nodes:               make(map[string]*supplyNode),
		lastTelemetryUevent: make(map[string]time.Time),
	}
	h.applySnapshot(initial, time.Time{})
	return h
}

// HasSupplies reports whether at least one power_supply node is currently present.
func (h *Hub) HasSupplies() bool {
	if h == nil {
		return false
	}
	h.mu.RLock()
	has := len(h.nodes) > 0
	h.mu.RUnlock()
	return has
}

// Start registers the root container MountNamespace and enables dynamic uevent
// emission for subsequent host updates. Safe to call once during Stage/Restore.
func (h *Hub) Start(creds *auth.Credentials, mns *vfs.MountNamespace) {
	if h == nil {
		return
	}
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	if h.closed.Load() || h.started {
		return
	}
	h.mu.Lock()
	h.rootCreds = creds
	if mns != nil && !slices.Contains(h.mnsList, mns) {
		mns.IncRef()
		h.mnsList = append(h.mnsList, mns)
	}
	h.mu.Unlock()
	h.started = true
}

// AddMountNamespace tracks an additional container MountNamespace (e.g. a
// subcontainer sharing the sandbox) and reconciles /run/udev/data/+power_supply:*
// to close any attach/detach window between mountRootFor and registration.
func (h *Hub) AddMountNamespace(mns *vfs.MountNamespace) {
	if h == nil || mns == nil || h.closed.Load() {
		return
	}
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	if h.closed.Load() {
		return
	}
	h.mu.Lock()
	added := !slices.Contains(h.mnsList, mns)
	creds := h.rootCreds
	reconcile := added && h.kernel != nil && creds != nil
	if added {
		mns.IncRef()
		h.mnsList = append(h.mnsList, mns)
	}
	if reconcile {
		// Pin mns across ReconcileUdevPrefix against a concurrent RemoveMountNamespace.
		mns.IncRef()
	}
	desired := h.udevEntriesLocked()
	h.mu.Unlock()

	if !reconcile {
		return
	}
	ctx := h.kernel.SupervisorContext()
	defer mns.DecRef(ctx)
	_ = hostdev.ReconcileUdevPrefix(ctx, h.kernel, creds, mns, udevKeyPrefix, desired)
}

// RemoveMountNamespace drops a previously registered container MountNamespace.
func (h *Hub) RemoveMountNamespace(mns *vfs.MountNamespace) {
	if h == nil || mns == nil {
		return
	}
	h.mu.Lock()
	idx := slices.Index(h.mnsList, mns)
	if idx >= 0 {
		h.mnsList = slices.Delete(h.mnsList, idx, idx+1)
	}
	h.mu.Unlock()
	if idx >= 0 && h.kernel != nil {
		mns.DecRef(h.kernel.SupervisorContext())
	}
}

// ReconcileRestoredMountNamespace reconciles /run/udev/data/+power_supply:* in
// a restored root MountNamespace to match the Hub's current host snapshot.
// If the restored image has no /run/udev tmpfs mount, it silently returns nil.
func (h *Hub) ReconcileRestoredMountNamespace(creds *auth.Credentials, mns *vfs.MountNamespace) error {
	if h == nil || h.kernel == nil || creds == nil || mns == nil || h.closed.Load() {
		return nil
	}
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	if h.closed.Load() {
		return nil
	}
	h.mu.RLock()
	desired := h.udevEntriesLocked()
	h.mu.RUnlock()
	return hostdev.ReconcileUdevPrefix(h.kernel.SupervisorContext(), h.kernel, creds, mns, udevKeyPrefix, desired)
}

// LockForCheckpoint blocks concurrent host Update calls while Kernel.SaveTo
// snapshots /run/udev tmpfs and netlink queues. Safe to call on a nil receiver.
func (h *Hub) LockForCheckpoint() {
	if h == nil {
		return
	}
	h.applyMu.Lock()
}

// UnlockAfterCheckpoint releases the barrier acquired by LockForCheckpoint.
// Safe to call on a nil receiver.
func (h *Hub) UnlockAfterCheckpoint() {
	if h == nil {
		return
	}
	h.applyMu.Unlock()
}

// Update replaces the current power_supply snapshot, updating sysfs immediately,
// reconciling changed /run/udev entries, and broadcasting uevents according to
// key-state immediate / pure-telemetry 30 s throttling rules.
func (h *Hub) Update(snap Snapshot) {
	if h == nil {
		return
	}
	h.applySnapshot(snap, time.Now())
}

// Close releases all tracked MountNamespace references and stops future updates.
func (h *Hub) Close() {
	if h == nil || !h.closed.CompareAndSwap(false, true) {
		return
	}
	h.applyMu.Lock()
	defer h.applyMu.Unlock()

	h.mu.Lock()
	h.nodes = make(map[string]*supplyNode)
	mnsList := h.mnsList
	h.mnsList = nil
	h.mu.Unlock()

	if h.kernel != nil {
		ctx := h.kernel.SupervisorContext()
		for _, mns := range mnsList {
			mns.DecRef(ctx)
		}
	}
}

func (h *Hub) snapshotMNS() (*auth.Credentials, []*vfs.MountNamespace) {
	h.mu.RLock()
	creds := h.rootCreds
	out := slices.Clone(h.mnsList)
	for _, mns := range out {
		mns.IncRef()
	}
	h.mu.RUnlock()
	return creds, out
}

func (h *Hub) releaseMNS(list []*vfs.MountNamespace) {
	if h.kernel == nil || len(list) == 0 {
		return
	}
	ctx := h.kernel.SupervisorContext()
	for _, mns := range list {
		mns.DecRef(ctx)
	}
}

func (h *Hub) applySnapshot(snap Snapshot, now time.Time) {
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	if h.closed.Load() {
		return
	}

	desired := normalizeSnapshot(snap)
	udevOps, ueventOps := h.diffAndCommitLocked(desired, h.started, now)

	if len(udevOps) > 0 {
		creds, mnsList := h.snapshotMNS()
		defer h.releaseMNS(mnsList)
		for _, mns := range mnsList {
			for _, op := range udevOps {
				h.syncUdevEntry(creds, mns, op.name, op.content, op.remove)
			}
		}
	}
	for _, ev := range ueventOps {
		h.broadcastUevent(ev.action, ev.node)
	}
}

func (h *Hub) diffAndCommitLocked(desired map[string]*supplyNode, emitUevent bool, now time.Time) ([]udevSyncOp, []ueventOp) {
	h.mu.Lock()
	defer h.mu.Unlock()

	var udevOps []udevSyncOp
	var ueventOps []ueventOp

	removedNames := make([]string, 0)
	for name := range h.nodes {
		if _, exists := desired[name]; !exists {
			removedNames = append(removedNames, name)
		}
	}
	slices.Sort(removedNames)
	for _, name := range removedNames {
		old := h.nodes[name]
		delete(h.nodes, name)
		delete(h.lastTelemetryUevent, name)
		udevOps = append(udevOps, udevSyncOp{name: name, remove: true})
		if emitUevent {
			ueventOps = append(ueventOps, ueventOp{action: "remove", node: old})
		}
	}

	desiredNames := make([]string, 0, len(desired))
	for name := range desired {
		desiredNames = append(desiredNames, name)
	}
	slices.Sort(desiredNames)
	for _, name := range desiredNames {
		next := desired[name]
		old, existed := h.nodes[name]
		if !existed {
			h.nextGen++
			next.gen = h.nextGen
			h.nodes[name] = next
			delete(h.lastTelemetryUevent, name)
			udevOps = append(udevOps, udevSyncOp{name: name, content: formatUdevData(next)})
			if emitUevent {
				ueventOps = append(ueventOps, ueventOp{action: "add", node: next})
			}
			continue
		}
		if old.equal(next) {
			continue
		}
		next.gen = old.gen
		h.nodes[name] = next
		if newData := formatUdevData(next); formatUdevData(old) != newData {
			udevOps = append(udevOps, udevSyncOp{name: name, content: newData})
		}
		if emitUevent && h.shouldEmitChangeLocked(old, next, now) {
			ueventOps = append(ueventOps, ueventOp{action: "change", node: next})
		}
	}
	return udevOps, ueventOps
}

func (h *Hub) shouldEmitChangeLocked(old, next *supplyNode, now time.Time) bool {
	if old.keyStateChanged(next) {
		h.lastTelemetryUevent[next.name] = now
		return true
	}
	last := h.lastTelemetryUevent[next.name]
	if last.IsZero() || now.Sub(last) >= telemetryUeventInterval {
		h.lastTelemetryUevent[next.name] = now
		return true
	}
	return false
}
