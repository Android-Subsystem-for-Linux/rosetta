//go:build linux || android

package usb

import (
	"encoding/binary"
	"slices"
)

const (
	usbDTDevice    = uint8(0x01)
	usbDTConfig    = uint8(0x02)
	usbDTInterface = uint8(0x04)
	usbDTEndpoint  = uint8(0x05)

	usbDTDeviceSize    = 18
	usbDTConfigSize    = 9
	usbDTInterfaceSize = 9
	usbDTEndpointSize  = 7
)

// parsedDeviceDescriptor holds fields extracted from a validated hardware
// UsbDeviceConnection.getRawDescriptors() stream.
type parsedDeviceDescriptor struct {
	bcdUSB            uint16
	deviceClass       uint8
	deviceSubclass    uint8
	deviceProtocol    uint8
	maxPacketSize0    uint8
	vendorID          uint16
	productID         uint16
	bcdDevice         uint16
	numConfigurations uint8
	firstConfigValue  uint8
}

// ParseRawDescriptors validates and parses the leading 18-byte USB device
// descriptor (and optional first configuration's bConfigurationValue) from a
// hardware descriptor stream.
func ParseRawDescriptors(raw []byte) (parsedDeviceDescriptor, bool) {
	if len(raw) < usbDTDeviceSize || raw[0] != usbDTDeviceSize || raw[1] != usbDTDevice {
		return parsedDeviceDescriptor{}, false
	}
	parsed := parsedDeviceDescriptor{
		bcdUSB:            binary.LittleEndian.Uint16(raw[2:4]),
		deviceClass:       raw[4],
		deviceSubclass:    raw[5],
		deviceProtocol:    raw[6],
		maxPacketSize0:    raw[7],
		vendorID:          binary.LittleEndian.Uint16(raw[8:10]),
		productID:         binary.LittleEndian.Uint16(raw[10:12]),
		bcdDevice:         binary.LittleEndian.Uint16(raw[12:14]),
		numConfigurations: raw[17],
	}
	offset := usbDTDeviceSize
	for offset+2 <= len(raw) {
		dlen := int(raw[offset])
		dtype := raw[offset+1]
		if dlen < 2 || offset+dlen > len(raw) {
			break
		}
		if dtype == usbDTConfig && dlen >= usbDTConfigSize {
			parsed.firstConfigValue = raw[offset+5]
			break
		}
		offset += dlen
	}
	return parsed, true
}

// InferSpeedFromBcdUSB infers a conservative Linux enum usb_device_speed
// default from bcdUSB before the device has been opened for USBDEVFS_GET_SPEED.
func InferSpeedFromBcdUSB(bcdUSB uint16) uint8 {
	switch {
	case bcdUSB >= 0x0310:
		return speedSuperPlus
	case bcdUSB >= 0x0300:
		return speedSuper
	case bcdUSB >= 0x0200:
		return speedHigh
	case bcdUSB >= 0x0100:
		return speedFull
	default:
		return speedUnknown
	}
}

// DefaultMaxPacketSize0 returns the standard bMaxPacketSize0 implied by bcdUSB
// when hardware raw descriptors have not yet been read.
func DefaultMaxPacketSize0(bcdUSB uint16) uint8 {
	if bcdUSB >= 0x0300 {
		return 9 // USB 3.x encodes 2^9 = 512 bytes.
	}
	if bcdUSB >= 0x0200 {
		return 64
	}
	return 8
}

// SynthesizeRawDescriptors builds canonical Linux sysfs/usbdev_read binary
// descriptors (18-byte device descriptor followed by configuration, interface,
// and endpoint descriptors) from Android UsbDevice metadata so libusb and lsusb
// can enumerate without opening hardware or prompting for permission.
func SynthesizeRawDescriptors(snap DeviceSnapshot) []byte {
	bcdUSB := uint16(snap.BcdUSB)
	if bcdUSB == 0 {
		bcdUSB = 0x0200
	}
	maxPkt0 := DefaultMaxPacketSize0(bcdUSB)
	numConfigs := clampUint8(len(snap.Configs))
	var iManufacturer, iProduct, iSerial uint8
	if snap.Manufacturer != "" {
		iManufacturer = 1
	}
	if snap.Product != "" {
		iProduct = 2
	}
	if snap.Serial != "" {
		iSerial = 3
	}
	vid := uint16(snap.VendorID)
	pid := uint16(snap.ProductID)

	out := make([]byte, 0, usbDTDeviceSize+len(snap.Configs)*32)
	out = append(out,
		usbDTDeviceSize,
		usbDTDevice,
		byte(bcdUSB), byte(bcdUSB>>8),
		uint8(snap.DeviceClass),
		uint8(snap.DeviceSubclass),
		uint8(snap.DeviceProtocol),
		maxPkt0,
		byte(vid), byte(vid>>8),
		byte(pid), byte(pid>>8),
		0, 0, // bcdDevice is populated from real hardware descriptors on open.
		iManufacturer,
		iProduct,
		iSerial,
		numConfigs,
	)

	for idx, cfg := range snap.Configs {
		out = appendConfigDescriptor(out, cfg, idx)
	}
	return out
}

func appendConfigDescriptor(out []byte, cfg ConfigSnapshot, cfgIdx int) []byte {
	cfgValue := uint8(cfg.ConfigValue)
	if cfgValue == 0 {
		cfgValue = clampUint8(cfgIdx + 1)
	}
	uniqueIfaces := make(map[uint8]struct{}, len(cfg.Interfaces))
	body := make([]byte, 0, len(cfg.Interfaces)*16)
	for _, iface := range cfg.Interfaces {
		ifaceNum := uint8(iface.IfaceNumber)
		uniqueIfaces[ifaceNum] = struct{}{}
		body = append(body,
			usbDTInterfaceSize,
			usbDTInterface,
			ifaceNum,
			uint8(iface.AltSetting),
			clampUint8(len(iface.Endpoints)),
			uint8(iface.IfaceClass),
			uint8(iface.IfaceSubclass),
			uint8(iface.IfaceProtocol),
			0, // iInterface
		)
		for _, ep := range iface.Endpoints {
			maxPkt := uint16(ep.MaxPacketSize)
			body = append(body,
				usbDTEndpointSize,
				usbDTEndpoint,
				uint8(ep.Address),
				uint8(ep.Attributes),
				byte(maxPkt), byte(maxPkt>>8),
				uint8(ep.Interval),
			)
		}
	}

	totalLen := clampUint16(usbDTConfigSize + len(body))
	numIfaces := clampUint8(len(uniqueIfaces))
	maxPower2mA := clampUint8(int(cfg.MaxPowerMa / 2))
	attrs := uint8(cfg.Attributes) | 0x80 // Bit 7 is reserved 1 in USB 1.1/2.0/3.x.

	out = append(out,
		usbDTConfigSize,
		usbDTConfig,
		byte(totalLen), byte(totalLen>>8),
		numIfaces,
		cfgValue,
		0, // iConfiguration
		attrs,
		maxPower2mA,
	)
	return append(out, body...)
}

// ExtractActiveInterfaces returns active-configuration interface summaries
// deduplicated by interface number (preferring the lowest altSetting, matching
// Linux sysfs <dev>:<cfg>.<iface> directories).
func ExtractActiveInterfaces(snap DeviceSnapshot, activeConfig uint8) []usbIfaceRecord {
	var selected *ConfigSnapshot
	if activeConfig != 0 {
		for i := range snap.Configs {
			if uint8(snap.Configs[i].ConfigValue) == activeConfig {
				selected = &snap.Configs[i]
				break
			}
		}
	}
	if selected == nil && len(snap.Configs) > 0 {
		selected = &snap.Configs[0]
	}
	if selected == nil {
		return nil
	}
	cfgValue := uint8(selected.ConfigValue)
	if cfgValue == 0 {
		if activeConfig != 0 {
			cfgValue = activeConfig
		} else {
			cfgValue = 1
		}
	}

	byIface := make(map[uint8]usbIfaceRecord, len(selected.Interfaces))
	for _, iface := range selected.Interfaces {
		ifaceNum := uint8(iface.IfaceNumber)
		alt := uint8(iface.AltSetting)
		prev, exists := byIface[ifaceNum]
		if !exists || alt < prev.altSetting {
			byIface[ifaceNum] = usbIfaceRecord{
				configValue:   cfgValue,
				ifaceNumber:   ifaceNum,
				altSetting:    alt,
				ifaceClass:    uint8(iface.IfaceClass),
				ifaceSubclass: uint8(iface.IfaceSubclass),
				ifaceProtocol: uint8(iface.IfaceProtocol),
				numEndpoints:  clampUint8(len(iface.Endpoints)),
				ifaceName:     iface.IfaceName,
			}
		}
	}
	out := make([]usbIfaceRecord, 0, len(byIface))
	for _, rec := range byIface {
		out = append(out, rec)
	}
	slices.SortFunc(out, func(a, b usbIfaceRecord) int {
		if a.ifaceNumber < b.ifaceNumber {
			return -1
		}
		if a.ifaceNumber > b.ifaceNumber {
			return 1
		}
		return 0
	})
	return out
}

func clampUint8(v int) uint8 {
	if v <= 0 {
		return 0
	}
	if v > 0xff {
		return 0xff
	}
	return uint8(v)
}

func clampUint16(v int) uint16 {
	if v <= 0 {
		return 0
	}
	if v > 0xffff {
		return 0xffff
	}
	return uint16(v)
}
