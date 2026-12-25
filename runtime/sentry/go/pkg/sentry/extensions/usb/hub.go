//go:build linux || android

package usb

import (
	"bytes"
	stdctx "context"
	"fmt"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const (
	usbObjectPath        = dbus.ObjectPath("/dev/asl/Usb")
	usbInitialProbeLimit = 5 * time.Second
	usbConnectTimeout    = 5 * time.Second
	usbOpenTimeout       = 90 * time.Second
	usbCloseLeaseTimeout = 2 * time.Second
	usbMinBackoff        = 100 * time.Millisecond
	usbMaxBackoff        = 2 * time.Second
)

// EnsureHostFunc wakes or restarts the host UsbRole singleton on ENOENT/ECONNREFUSED.
type EnsureHostFunc = hostdev.EnsureHostFunc

type usbIfaceRecord struct {
	configValue   uint8
	ifaceNumber   uint8
	altSetting    uint8
	ifaceClass    uint8
	ifaceSubclass uint8
	ifaceProtocol uint8
	numEndpoints  uint8
	ifaceName     string
}

type usbDeviceRecord struct {
	deviceID          uint32
	busNum            uint8
	devNum            uint8
	portNum           uint8
	vendorID          uint16
	productID         uint16
	bcdDevice         uint16
	bcdUSB            uint16
	deviceClass       uint8
	deviceSubclass    uint8
	deviceProtocol    uint8
	maxPacketSize0    uint8
	numConfigurations uint8
	activeConfig      uint8
	speedCode         uint8
	hasPermission     bool
	manufacturer      string
	product           string
	serial            string
	rawDescriptors    []byte
	interfaces        []usbIfaceRecord

	gen     uint64
	vfsImpl *usbCharDevice
}

func (d *usbDeviceRecord) sysfsName() string {
	return fmt.Sprintf("%d-%d", d.busNum, d.portNum)
}

func (d *usbDeviceRecord) ifaceSysfsName(iface usbIfaceRecord) string {
	return fmt.Sprintf("%s:%d.%d", d.sysfsName(), iface.configValue, iface.ifaceNumber)
}

func (d *usbDeviceRecord) metaEqual(other *usbDeviceRecord) bool {
	return d.deviceID == other.deviceID &&
		d.busNum == other.busNum &&
		d.devNum == other.devNum &&
		d.portNum == other.portNum &&
		d.vendorID == other.vendorID &&
		d.productID == other.productID &&
		d.bcdDevice == other.bcdDevice &&
		d.bcdUSB == other.bcdUSB &&
		d.deviceClass == other.deviceClass &&
		d.deviceSubclass == other.deviceSubclass &&
		d.deviceProtocol == other.deviceProtocol &&
		d.maxPacketSize0 == other.maxPacketSize0 &&
		d.numConfigurations == other.numConfigurations &&
		d.activeConfig == other.activeConfig &&
		d.speedCode == other.speedCode &&
		d.hasPermission == other.hasPermission &&
		d.manufacturer == other.manufacturer &&
		d.product == other.product &&
		d.serial == other.serial &&
		bytes.Equal(d.rawDescriptors, other.rawDescriptors) &&
		slices.Equal(d.interfaces, other.interfaces)
}

type usbBusState struct {
	busNum     uint8
	superSpeed bool
	gen        uint64
	vfsImpl    *usbCharDevice
}

// Hub owns the container-wide USB device registry, hotplug P2P D-Bus loop,
// dynamic /dev/bus/usb + /sys/bus/usb + /run/udev synchronization, and uevents.
type Hub struct {
	kernel     *kernel.Kernel
	socketPath string
	ensureHost EnsureHostFunc

	// applyMu serializes all topology + VFS/devnode/udev/uevent side effects.
	// Lock ordering: applyMu -> mu (never acquire applyMu while holding mu).
	applyMu sync.Mutex

	mu        sync.RWMutex
	rootCreds *auth.Credentials
	devices   map[uint32]*usbDeviceRecord
	buses     map[uint8]*usbBusState
	mnsList   []*vfs.MountNamespace
	nextGen   uint64

	connMu       sync.Mutex
	conn         *dbus.Conn
	proxy        *Usb1
	connReady    chan struct{}
	reconnectNow chan struct{}

	nextSeqnum atomic.Uint64
	started    atomic.Bool
	closed     atomic.Bool

	ctx    stdctx.Context
	cancel stdctx.CancelFunc
	wg     sync.WaitGroup
}

// NewHub creates a USB Hub and performs a bounded initial ListDevices probe so
// already-attached USB devices exist in VFS, sysfs, and /run/udev before init runs.
func NewHub(k *kernel.Kernel, socketPath string, ensureHost EnsureHostFunc) *Hub {
	ctx, cancel := stdctx.WithCancel(stdctx.Background())
	h := &Hub{
		kernel:       k,
		socketPath:   socketPath,
		ensureHost:   ensureHost,
		devices:      make(map[uint32]*usbDeviceRecord),
		buses:        make(map[uint8]*usbBusState),
		connReady:    make(chan struct{}),
		reconnectNow: make(chan struct{}, 1),
		ctx:          ctx,
		cancel:       cancel,
	}
	if socketPath != "" {
		probeCtx, probeCancel := stdctx.WithTimeout(ctx, usbInitialProbeLimit)
		if err := h.probeInitialDevices(probeCtx); err != nil {
			log.Warningf("usb: initial probe of %q failed, background loop will retry: %v", socketPath, err)
		}
		probeCancel()
	}
	return h
}

// Start registers the root container MountNamespace and spawns the background
// hotplug watch loop. Safe to call once during boot.Stage().
func (h *Hub) Start(creds *auth.Credentials, mns *vfs.MountNamespace) {
	if h == nil || !h.started.CompareAndSwap(false, true) {
		return
	}
	h.applyMu.Lock()
	h.mu.Lock()
	h.rootCreds = creds
	if mns != nil {
		mns.IncRef()
		h.mnsList = append(h.mnsList, mns)
	}
	h.mu.Unlock()
	h.applyMu.Unlock()
	if h.socketPath == "" {
		return
	}
	h.wg.Add(1)
	go h.runLoop()
}

// AddMountNamespace tracks an additional container MountNamespace (e.g. a
// subcontainer sharing the sandbox) and synchronizes currently attached USB
// nodes into it so no hotplug event is missed across mount setup.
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
	if added {
		mns.IncRef()
		h.mnsList = append(h.mnsList, mns)
	}
	buses := make([]uint8, 0, len(h.buses))
	for b := range h.buses {
		buses = append(buses, b)
	}
	devs := make([]*usbDeviceRecord, 0, len(h.devices))
	for _, d := range h.devices {
		devs = append(devs, d)
	}
	h.mu.Unlock()

	if !added {
		return
	}
	for _, busNum := range buses {
		h.createDevNodeInMNS(mns, busNum, 1, 0o444)
	}
	for _, dev := range devs {
		h.createDevNodeInMNS(mns, dev.busNum, dev.devNum, 0o666)
		h.syncUdevEntry(mns, dev, false)
	}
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

// Close stops the hotplug loop, closes the P2P D-Bus link, unregisters all VFS
// USB char devices, and releases all MountNamespace references.
func (h *Hub) Close() {
	if h == nil || !h.closed.CompareAndSwap(false, true) {
		return
	}
	h.cancel()
	h.connMu.Lock()
	conn := h.conn
	h.conn = nil
	h.proxy = nil
	h.connMu.Unlock()
	if conn != nil {
		_ = conn.Close()
	}
	h.wg.Wait()

	h.applyMu.Lock()
	defer h.applyMu.Unlock()

	h.mu.Lock()
	devs := h.devices
	h.devices = make(map[uint32]*usbDeviceRecord)
	buses := h.buses
	h.buses = make(map[uint8]*usbBusState)
	mnsList := h.mnsList
	h.mnsList = nil
	h.mu.Unlock()

	for _, d := range devs {
		h.unregisterVFSNode(d.busNum, d.devNum, d.vfsImpl)
	}
	for _, b := range buses {
		h.unregisterVFSNode(b.busNum, 1, b.vfsImpl)
	}
	if h.kernel != nil {
		ctx := h.kernel.SupervisorContext()
		for _, mns := range mnsList {
			mns.DecRef(ctx)
		}
	}
}

func (h *Hub) snapshotMNS() []*vfs.MountNamespace {
	h.mu.RLock()
	out := slices.Clone(h.mnsList)
	for _, mns := range out {
		mns.IncRef()
	}
	h.mu.RUnlock()
	return out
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

func (h *Hub) reconcileDevices(incoming []*usbDeviceRecord, emitUevent bool) {
	seen := make(map[uint32]struct{}, len(incoming))
	for _, rec := range incoming {
		seen[rec.deviceID] = struct{}{}
	}
	h.mu.RLock()
	var toRemove []uint32
	for id := range h.devices {
		if _, ok := seen[id]; !ok {
			toRemove = append(toRemove, id)
		}
	}
	h.mu.RUnlock()

	for _, id := range toRemove {
		h.applyDeviceRemove(id, emitUevent)
	}
	for _, rec := range incoming {
		h.applyDeviceUpsert(rec, emitUevent)
	}
}

type upsertOutcome struct {
	isNewBus    bool
	newBusImpl  *usbCharDevice
	isNewDev    bool
	changed     bool
	prevToUnreg *usbDeviceRecord
}

func (h *Hub) upsertStateLocked(rec *usbDeviceRecord, allowInsert bool) upsertOutcome {
	var out upsertOutcome
	h.mu.Lock()
	defer h.mu.Unlock()

	existing, exists := h.devices[rec.deviceID]
	if !exists && !allowInsert {
		return out
	}

	bus, hasBus := h.buses[rec.busNum]
	if !hasBus {
		h.nextGen++
		out.newBusImpl = &usbCharDevice{hub: h, busNum: rec.busNum, isRootHub: true}
		bus = &usbBusState{
			busNum:     rec.busNum,
			superSpeed: rec.speedCode >= speedSuper,
			gen:        h.nextGen,
			vfsImpl:    out.newBusImpl,
		}
		h.buses[rec.busNum] = bus
		out.isNewBus = true
	} else if rec.speedCode >= speedSuper && !bus.superSpeed {
		bus.superSpeed = true
		h.nextGen++
		bus.gen = h.nextGen
	}

	if !exists {
		h.nextGen++
		rec.gen = h.nextGen
		rec.vfsImpl = &usbCharDevice{hub: h, deviceID: rec.deviceID, busNum: rec.busNum}
		h.devices[rec.deviceID] = rec
		out.isNewDev = true
		out.changed = true
	} else if !existing.metaEqual(rec) {
		sameNode := existing.busNum == rec.busNum && existing.devNum == rec.devNum
		h.nextGen++
		rec.gen = h.nextGen
		if sameNode {
			rec.vfsImpl = existing.vfsImpl
		} else {
			out.prevToUnreg = existing
			rec.vfsImpl = &usbCharDevice{hub: h, deviceID: rec.deviceID, busNum: rec.busNum}
		}
		h.devices[rec.deviceID] = rec
		out.changed = true
	}
	return out
}

func (h *Hub) applyUpsertEffects(rec *usbDeviceRecord, out upsertOutcome, emitUevent bool) {
	if !out.changed {
		return
	}
	mnsList := h.snapshotMNS()
	defer h.releaseMNS(mnsList)

	if out.prevToUnreg != nil {
		h.unregisterVFSNode(out.prevToUnreg.busNum, out.prevToUnreg.devNum, out.prevToUnreg.vfsImpl)
		for _, mns := range mnsList {
			h.removeDevNodeInMNS(mns, out.prevToUnreg.busNum, out.prevToUnreg.devNum, false)
			h.syncUdevEntry(mns, out.prevToUnreg, true)
		}
	}
	if out.isNewBus {
		_ = h.registerVFSNode(rec.busNum, 1, 0o444, out.newBusImpl)
		for _, mns := range mnsList {
			h.createDevNodeInMNS(mns, rec.busNum, 1, 0o444)
		}
	}
	if out.isNewDev || out.prevToUnreg != nil {
		_ = h.registerVFSNode(rec.busNum, rec.devNum, 0o666, rec.vfsImpl)
		for _, mns := range mnsList {
			h.createDevNodeInMNS(mns, rec.busNum, rec.devNum, 0o666)
		}
	}
	for _, mns := range mnsList {
		h.syncUdevEntry(mns, rec, false)
	}
	if emitUevent {
		if out.isNewDev {
			h.broadcastUevent("add", rec)
		} else {
			h.broadcastUevent("change", rec)
		}
	}
}

func (h *Hub) applyDeviceUpsert(rec *usbDeviceRecord, emitUevent bool) {
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	out := h.upsertStateLocked(rec, true /* allowInsert */)
	h.applyUpsertEffects(rec, out, emitUevent)
}

// updateOpenedDevice enriches metadata for an already-attached device after
// OpenDevice returns without resurrecting a device removed concurrently.
func (h *Hub) updateOpenedDevice(rec *usbDeviceRecord) {
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	out := h.upsertStateLocked(rec, false /* allowInsert */)
	h.applyUpsertEffects(rec, out, true)
}

func (h *Hub) applyDeviceRemove(deviceID uint32, emitUevent bool) {
	h.applyMu.Lock()
	defer h.applyMu.Unlock()

	h.mu.Lock()
	removed, ok := h.devices[deviceID]
	if !ok {
		h.mu.Unlock()
		return
	}
	delete(h.devices, deviceID)
	busStillUsed := false
	for _, dev := range h.devices {
		if dev.busNum == removed.busNum {
			busStillUsed = true
			break
		}
	}
	var removedBus *usbBusState
	if !busStillUsed {
		removedBus = h.buses[removed.busNum]
		delete(h.buses, removed.busNum)
	}
	h.mu.Unlock()

	h.unregisterVFSNode(removed.busNum, removed.devNum, removed.vfsImpl)
	if removedBus != nil {
		h.unregisterVFSNode(removedBus.busNum, 1, removedBus.vfsImpl)
	}

	mnsList := h.snapshotMNS()
	defer h.releaseMNS(mnsList)
	for _, mns := range mnsList {
		h.removeDevNodeInMNS(mns, removed.busNum, removed.devNum, false)
		if removedBus != nil {
			h.removeDevNodeInMNS(mns, removedBus.busNum, 1, true)
		}
		h.syncUdevEntry(mns, removed, true)
	}
	if emitUevent {
		h.broadcastUevent("remove", removed)
	}
}

func (h *Hub) getDevice(deviceID uint32) (*usbDeviceRecord, bool) {
	h.mu.RLock()
	defer h.mu.RUnlock()
	dev, ok := h.devices[deviceID]
	if !ok {
		return nil, false
	}
	copyRec := *dev
	copyRec.rawDescriptors = bytes.Clone(dev.rawDescriptors)
	copyRec.interfaces = slices.Clone(dev.interfaces)
	return &copyRec, true
}

func (h *Hub) updateActiveConfig(deviceID uint32, cfgVal uint8) {
	h.mu.Lock()
	if dev, ok := h.devices[deviceID]; ok && dev.activeConfig != cfgVal {
		dev.activeConfig = cfgVal
		h.nextGen++
		dev.gen = h.nextGen
	}
	h.mu.Unlock()
}
