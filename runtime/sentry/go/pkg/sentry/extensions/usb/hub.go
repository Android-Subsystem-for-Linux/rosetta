//go:build linux || android

package usb

import (
	"bytes"
	stdctx "context"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const usbOpenTimeout = 90 * time.Second

// Hub owns the container-wide USB device registry, deterministic bus/dev/port
// slot allocation, dynamic /dev/bus/usb + /sys/bus/usb + /run/udev sync, and
// netlink uevent broadcasts backed directly by an in-process Host.
type Hub struct {
	kernel *kernel.Kernel
	host   Host

	// applyMu serializes all topology + VFS/devnode/udev/uevent side effects
	// and acts as the shutdown barrier against Hub.Close().
	// Lock ordering: applyMu -> mu (never acquire applyMu while holding mu).
	applyMu sync.Mutex

	mu         sync.RWMutex
	rootCreds  *auth.Credentials
	devices    map[uint32]*usbDeviceRecord
	buses      map[uint8]*usbBusState
	usedBusDev map[busDevKey]struct{}
	usedPorts  map[uint8]map[uint8]struct{}
	mnsList    []*vfs.MountNamespace
	nextGen    uint64

	nextSeqnum atomic.Uint64
	started    atomic.Bool
	closed     atomic.Bool

	ctx    stdctx.Context
	cancel stdctx.CancelFunc
}

// NewHub creates a USB Hub and synchronously seeds any initially attached
// devices so they exist in VFS, sysfs, and /run/udev before guest init runs.
func NewHub(k *kernel.Kernel, host Host, initial []DeviceSnapshot) *Hub {
	ctx, cancel := stdctx.WithCancel(stdctx.Background())
	h := &Hub{
		kernel:     k,
		host:       host,
		devices:    make(map[uint32]*usbDeviceRecord, len(initial)),
		buses:      make(map[uint8]*usbBusState),
		usedBusDev: make(map[busDevKey]struct{}, len(initial)),
		usedPorts:  make(map[uint8]map[uint8]struct{}),
		ctx:        ctx,
		cancel:     cancel,
	}
	for _, snap := range initial {
		h.applyDeviceSnapshot(snap, false /* emitUevent */)
	}
	return h
}

// Start registers the root container MountNamespace and enables dynamic uevent
// emission for subsequent hotplug changes. Safe to call once during boot.Stage().
func (h *Hub) Start(creds *auth.Credentials, mns *vfs.MountNamespace) {
	if h == nil || !h.started.CompareAndSwap(false, true) {
		return
	}
	h.applyMu.Lock()
	if !h.closed.Load() {
		h.mu.Lock()
		h.rootCreds = creds
		if mns != nil {
			mns.IncRef()
			h.mnsList = append(h.mnsList, mns)
		}
		h.mu.Unlock()
	}
	h.applyMu.Unlock()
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

// Close cancels in-flight host opens, unregisters all VFS USB char devices,
// and releases all MountNamespace references. Acquiring applyMu guarantees no
// concurrent hotplug or enrich call touches Kernel VFS after Close returns.
func (h *Hub) Close() {
	if h == nil || !h.closed.CompareAndSwap(false, true) {
		return
	}
	h.cancel()

	h.applyMu.Lock()
	defer h.applyMu.Unlock()

	h.mu.Lock()
	devs := h.devices
	h.devices = make(map[uint32]*usbDeviceRecord)
	buses := h.buses
	h.buses = make(map[uint8]*usbBusState)
	h.usedBusDev = make(map[busDevKey]struct{})
	h.usedPorts = make(map[uint8]map[uint8]struct{})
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

// OnDeviceAttached registers a newly attached device or merges updated Android
// metadata onto an existing device without overwriting hardware-enriched fields.
func (h *Hub) OnDeviceAttached(snap DeviceSnapshot) {
	if h == nil {
		return
	}
	h.applyDeviceSnapshot(snap, h.started.Load())
}

// OnDeviceDetached removes a detached device and frees its bus/dev/port slots.
func (h *Hub) OnDeviceDetached(deviceID uint32) {
	if h == nil {
		return
	}
	h.applyDeviceRemove(deviceID, h.started.Load())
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

type upsertOutcome struct {
	isNewBus   bool
	newBusImpl *usbCharDevice
	isNewDev   bool
	changed    bool
	rec        *usbDeviceRecord
}

func (h *Hub) applyDeviceSnapshot(snap DeviceSnapshot, emitUevent bool) {
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	if h.closed.Load() {
		return
	}
	out := h.upsertSnapshotLocked(snap)
	h.applyUpsertEffects(out, emitUevent)
}

func (h *Hub) upsertSnapshotLocked(snap DeviceSnapshot) upsertOutcome {
	h.mu.Lock()
	defer h.mu.Unlock()

	if existing, exists := h.devices[snap.DeviceID]; exists {
		next := *existing
		next.rawDescriptors = existing.rawDescriptors
		next.interfaces = existing.interfaces
		next.hasPermission = existing.hasPermission || snap.HasPermission
		if snap.Manufacturer != "" {
			next.manufacturer = snap.Manufacturer
		}
		if snap.Product != "" {
			next.product = snap.Product
		}
		if snap.Serial != "" {
			next.serial = snap.Serial
		}
		if existing.metaEqual(&next) {
			return upsertOutcome{}
		}
		h.nextGen++
		next.gen = h.nextGen
		rec := &next
		h.devices[snap.DeviceID] = rec
		return upsertOutcome{changed: true, rec: rec}
	}

	busNum, devNum, ok := h.allocBusDevLocked(snap.BusNum, snap.DevNum)
	if !ok {
		return upsertOutcome{}
	}
	portNum, ok := h.allocPortLocked(busNum)
	if !ok {
		return upsertOutcome{}
	}

	bcdUSB := uint16(snap.BcdUSB)
	if bcdUSB == 0 {
		bcdUSB = 0x0200
	}
	var activeConfig uint8
	if len(snap.Configs) > 0 {
		if uint8(snap.Configs[0].ConfigValue) != 0 {
			activeConfig = uint8(snap.Configs[0].ConfigValue)
		} else {
			activeConfig = 1
		}
	}
	speed := InferSpeedFromBcdUSB(bcdUSB)
	isNewBus, newBusImpl := h.ensureBusLocked(busNum, speed)

	h.nextGen++
	rec := &usbDeviceRecord{
		deviceID:          snap.DeviceID,
		busNum:            busNum,
		devNum:            devNum,
		portNum:           portNum,
		vendorID:          uint16(snap.VendorID),
		productID:         uint16(snap.ProductID),
		bcdUSB:            bcdUSB,
		deviceClass:       uint8(snap.DeviceClass),
		deviceSubclass:    uint8(snap.DeviceSubclass),
		deviceProtocol:    uint8(snap.DeviceProtocol),
		maxPacketSize0:    DefaultMaxPacketSize0(bcdUSB),
		numConfigurations: clampUint8(len(snap.Configs)),
		activeConfig:      activeConfig,
		speedCode:         speed,
		hasPermission:     snap.HasPermission,
		manufacturer:      snap.Manufacturer,
		product:           snap.Product,
		serial:            snap.Serial,
		rawDescriptors:    SynthesizeRawDescriptors(snap),
		interfaces:        ExtractActiveInterfaces(snap, activeConfig),
		gen:               h.nextGen,
		vfsImpl:           &usbCharDevice{hub: h, deviceID: snap.DeviceID, busNum: busNum},
	}

	h.usedBusDev[busDevKey{bus: busNum, dev: devNum}] = struct{}{}
	if h.usedPorts[busNum] == nil {
		h.usedPorts[busNum] = make(map[uint8]struct{})
	}
	h.usedPorts[busNum][portNum] = struct{}{}
	h.devices[snap.DeviceID] = rec
	return upsertOutcome{
		isNewBus:   isNewBus,
		newBusImpl: newBusImpl,
		isNewDev:   true,
		changed:    true,
		rec:        rec,
	}
}

// enrichFromOpen merges hardware-exact descriptors, serial number, and
// kernel-reported link speed into an already-attached device after openDevice
// succeeds. Returns false if the Hub is closed or the device detached in flight.
func (h *Hub) enrichFromOpen(deviceID uint32, rawDescriptors []byte, serial string, speedCode uint8) bool {
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	if h.closed.Load() {
		return false
	}

	h.mu.Lock()
	existing, exists := h.devices[deviceID]
	if !exists {
		h.mu.Unlock()
		return false
	}
	next := *existing
	next.rawDescriptors = existing.rawDescriptors
	next.interfaces = existing.interfaces
	next.hasPermission = true
	if serial != "" {
		next.serial = serial
	}
	if speedCode != speedUnknown {
		next.speedCode = speedCode
	}
	if parsed, ok := ParseRawDescriptors(rawDescriptors); ok {
		next.bcdUSB = parsed.bcdUSB
		next.deviceClass = parsed.deviceClass
		next.deviceSubclass = parsed.deviceSubclass
		next.deviceProtocol = parsed.deviceProtocol
		next.maxPacketSize0 = parsed.maxPacketSize0
		next.vendorID = parsed.vendorID
		next.productID = parsed.productID
		next.bcdDevice = parsed.bcdDevice
		next.numConfigurations = parsed.numConfigurations
		if next.activeConfig == 0 && parsed.firstConfigValue != 0 {
			next.activeConfig = parsed.firstConfigValue
		}
		next.rawDescriptors = bytes.Clone(rawDescriptors)
	}

	var out upsertOutcome
	if !existing.metaEqual(&next) {
		h.ensureBusLocked(next.busNum, next.speedCode)
		h.nextGen++
		next.gen = h.nextGen
		rec := &next
		h.devices[deviceID] = rec
		out = upsertOutcome{changed: true, rec: rec}
	}
	h.mu.Unlock()

	h.applyUpsertEffects(out, h.started.Load())
	return true
}

func (h *Hub) applyUpsertEffects(out upsertOutcome, emitUevent bool) {
	if !out.changed || out.rec == nil {
		return
	}
	rec := out.rec
	// Register all VFS char devices before touching MountNamespaces, udev, or
	// uevents so registration failures roll back cleanly without ghost nodes.
	if out.isNewBus {
		if err := h.registerVFSNode(rec.busNum, 1, 0o444, out.newBusImpl); err != nil {
			log.Warningf("usb: register bus node bus=%d dev=1 deviceID=%d failed: %v", rec.busNum, rec.deviceID, err)
			h.rollbackNewDevice(rec.deviceID)
			return
		}
	}
	if out.isNewDev {
		if err := h.registerVFSNode(rec.busNum, rec.devNum, 0o666, rec.vfsImpl); err != nil {
			log.Warningf("usb: register dev node bus=%d dev=%d deviceID=%d failed: %v", rec.busNum, rec.devNum, rec.deviceID, err)
			if out.isNewBus {
				h.unregisterVFSNode(rec.busNum, 1, out.newBusImpl)
			}
			h.rollbackNewDevice(rec.deviceID)
			return
		}
	}

	mnsList := h.snapshotMNS()
	defer h.releaseMNS(mnsList)

	if out.isNewBus {
		for _, mns := range mnsList {
			h.createDevNodeInMNS(mns, rec.busNum, 1, 0o444)
		}
	}
	if out.isNewDev {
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

func (h *Hub) rollbackNewDevice(deviceID uint32) {
	h.mu.Lock()
	h.removeDeviceLocked(deviceID)
	h.mu.Unlock()
}

func (h *Hub) removeDeviceLocked(deviceID uint32) (*usbDeviceRecord, *usbBusState, bool) {
	removed, ok := h.devices[deviceID]
	if !ok {
		return nil, nil, false
	}
	delete(h.devices, deviceID)
	delete(h.usedBusDev, busDevKey{bus: removed.busNum, dev: removed.devNum})
	if ports := h.usedPorts[removed.busNum]; ports != nil {
		delete(ports, removed.portNum)
		if len(ports) == 0 {
			delete(h.usedPorts, removed.busNum)
		}
	}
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
	return removed, removedBus, true
}

func (h *Hub) applyDeviceRemove(deviceID uint32, emitUevent bool) {
	h.applyMu.Lock()
	defer h.applyMu.Unlock()
	if h.closed.Load() {
		return
	}

	h.mu.Lock()
	removed, removedBus, ok := h.removeDeviceLocked(deviceID)
	h.mu.Unlock()
	if !ok {
		return
	}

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
		next := *dev
		next.activeConfig = cfgVal
		h.nextGen++
		next.gen = h.nextGen
		h.devices[deviceID] = &next
	}
	h.mu.Unlock()
}

func (h *Hub) releaseHostLease() {
	if h.host != nil {
		h.host.ReleaseLease()
	}
}
