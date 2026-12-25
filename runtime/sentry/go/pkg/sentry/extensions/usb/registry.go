//go:build linux || android

package usb

import (
	"bytes"
	"fmt"
	"slices"
)

const (
	maxUSBBus  = uint8(64)
	minUSBDev  = uint8(2) // devnum 1 is reserved for the synthetic root hub usb<B>.
	maxUSBDev  = uint8(127)
	maxUSBPort = uint8(127)
)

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

type busDevKey struct {
	bus uint8
	dev uint8
}

func (h *Hub) allocBusDevLocked(preferredBus, preferredDev uint32) (uint8, uint8, bool) {
	if preferredBus >= 1 && preferredBus <= uint32(maxUSBBus) &&
		preferredDev >= uint32(minUSBDev) && preferredDev <= uint32(maxUSBDev) {
		bus, dev := uint8(preferredBus), uint8(preferredDev)
		if _, used := h.usedBusDev[busDevKey{bus: bus, dev: dev}]; !used {
			return bus, dev, true
		}
	}
	startBus := uint8(1)
	if preferredBus >= 1 && preferredBus <= uint32(maxUSBBus) {
		startBus = uint8(preferredBus)
	}
	for offset := range uint16(maxUSBBus) {
		bus := uint8((uint16(startBus-1)+offset)%uint16(maxUSBBus)) + 1
		for dev := minUSBDev; dev <= maxUSBDev; dev++ {
			if _, used := h.usedBusDev[busDevKey{bus: bus, dev: dev}]; !used {
				return bus, dev, true
			}
		}
	}
	return 0, 0, false
}

func (h *Hub) allocPortLocked(busNum uint8) (uint8, bool) {
	used := h.usedPorts[busNum]
	for port := uint8(1); port <= maxUSBPort; port++ {
		if _, exists := used[port]; !exists {
			return port, true
		}
	}
	return 0, false
}

func (h *Hub) ensureBusLocked(busNum uint8, speedCode uint8) (bool, *usbCharDevice) {
	bus, exists := h.buses[busNum]
	if !exists {
		h.nextGen++
		impl := &usbCharDevice{hub: h, busNum: busNum, isRootHub: true}
		h.buses[busNum] = &usbBusState{
			busNum:     busNum,
			superSpeed: speedCode >= speedSuper,
			gen:        h.nextGen,
			vfsImpl:    impl,
		}
		return true, impl
	}
	if speedCode >= speedSuper && !bus.superSpeed {
		bus.superSpeed = true
		h.nextGen++
		bus.gen = h.nextGen
	}
	return false, nil
}
