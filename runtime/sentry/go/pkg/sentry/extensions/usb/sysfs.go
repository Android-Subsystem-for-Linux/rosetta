//go:build linux || android

package usb

import (
	"fmt"
	"strconv"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

const (
	platformUsbNodeName = "asl-usb"
	sysPlatformUsbPath  = "/devices/platform/" + platformUsbNodeName
)

// PopulateSysfs installs live DynamicDirProvider trees under
// /sys/devices/platform/asl-usb, /sys/bus/platform/devices/asl-usb,
// /sys/bus/usb/{devices,drivers}, and /sys/dev/char without overwriting
// sibling platform devices such as virtio_gpu.
func (h *Hub) PopulateSysfs(custom *sys.CustomSysfs) {
	platform := hostdev.EnsureVirtualSysfsDir(custom, "platform")
	platform.Dirs[platformUsbNodeName] = &sys.CustomDir{
		Symlinks: map[string]string{
			"subsystem": "../../../bus/platform",
		},
		DynamicProvider: &aslUsbPlatformProvider{hub: h},
	}

	platformBus := hostdev.EnsureSysfsDir(&custom.Bus, "platform", "devices")
	platformBus.Symlinks[platformUsbNodeName] = "../../../devices/platform/" + platformUsbNodeName

	usbBus := hostdev.EnsureSysfsDir(&custom.Bus, "usb")
	usbBus.Dirs["devices"] = &sys.CustomDir{
		DynamicProvider: &busUsbDevicesProvider{hub: h},
	}
	usbBus.Dirs["drivers"] = &sys.CustomDir{}

	custom.DevCharProvider = &devCharUsbProvider{hub: h}
}

func parseUsbBusName(name string) (uint8, bool) {
	s, ok := strings.CutPrefix(name, "usb")
	if !ok || s == "" {
		return 0, false
	}
	v, err := strconv.ParseUint(s, 10, 8)
	if err != nil || v == 0 || fmt.Sprintf("usb%d", v) != name {
		return 0, false
	}
	return uint8(v), true
}

func parseDevPortName(name string) (uint8, uint8, bool) {
	bStr, pStr, ok := strings.Cut(name, "-")
	if !ok || strings.Contains(pStr, ":") {
		return 0, 0, false
	}
	b, err := strconv.ParseUint(bStr, 10, 8)
	if err != nil || b == 0 {
		return 0, 0, false
	}
	p, err := strconv.ParseUint(pStr, 10, 8)
	if err != nil || p == 0 {
		return 0, 0, false
	}
	return uint8(b), uint8(p), fmt.Sprintf("%d-%d", b, p) == name
}

func parseIfaceName(name string) (busNum, portNum, cfgVal, ifaceNum uint8, ok bool) {
	devPart, rest, hasColon := strings.Cut(name, ":")
	if !hasColon {
		return 0, 0, 0, 0, false
	}
	busNum, portNum, validDev := parseDevPortName(devPart)
	if !validDev {
		return 0, 0, 0, 0, false
	}
	cfgStr, ifStr, hasDot := strings.Cut(rest, ".")
	if !hasDot {
		return 0, 0, 0, 0, false
	}
	cfg, err := strconv.ParseUint(cfgStr, 10, 8)
	if err != nil {
		return 0, 0, 0, 0, false
	}
	ifc, err := strconv.ParseUint(ifStr, 10, 8)
	if err != nil {
		return 0, 0, 0, 0, false
	}
	if fmt.Sprintf("%d-%d:%d.%d", busNum, portNum, cfg, ifc) != name {
		return 0, 0, 0, 0, false
	}
	return busNum, portNum, uint8(cfg), uint8(ifc), true
}

func parseUsbCharMinor(name string) (uint8, uint8, bool) {
	majorStr, minorStr, ok := strings.Cut(name, ":")
	if !ok || majorStr != "189" {
		return 0, 0, false
	}
	minor, err := strconv.ParseUint(minorStr, 10, 32)
	if err != nil || minor >= 64*128 || fmt.Sprintf("189:%d", minor) != name {
		return 0, 0, false
	}
	busNum := uint8(minor/128) + 1
	devNum := uint8(minor%128) + 1
	return busNum, devNum, true
}

// aslUsbPlatformProvider serves /sys/devices/platform/asl-usb (children: usb<B>).
type aslUsbPlatformProvider struct {
	hub *Hub
}

func (p *aslUsbPlatformProvider) EntryValid(name string, gen uint64) bool {
	busNum, ok := parseUsbBusName(name)
	if !ok {
		return false
	}
	p.hub.mu.RLock()
	bus, exists := p.hub.buses[busNum]
	valid := exists && bus.gen == gen
	p.hub.mu.RUnlock()
	return valid
}

func (p *aslUsbPlatformProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	busNum, ok := parseUsbBusName(name)
	if !ok {
		return sys.DynamicEntry{}, false
	}
	p.hub.mu.RLock()
	bus, exists := p.hub.buses[busNum]
	var gen uint64
	if exists {
		gen = bus.gen
	}
	p.hub.mu.RUnlock()
	if !exists {
		return sys.DynamicEntry{}, false
	}
	return sys.DynamicEntry{
		Name: name,
		Kind: sys.DynamicEntryDir,
		Gen:  gen,
		Dir:  &rootHubDirProvider{hub: p.hub, busNum: busNum},
	}, true
}

func (p *aslUsbPlatformProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	out := make([]sys.DynamicEntry, 0, len(p.hub.buses))
	for _, bus := range p.hub.buses {
		out = append(out, sys.DynamicEntry{
			Name: fmt.Sprintf("usb%d", bus.busNum),
			Kind: sys.DynamicEntryDir,
			Gen:  bus.gen,
			Dir:  &rootHubDirProvider{hub: p.hub, busNum: bus.busNum},
		})
	}
	return sortEntries(out)
}

var rootHubStaticAttrNames = map[string]struct{}{
	"subsystem": {}, "busnum": {}, "devnum": {}, "dev": {}, "devpath": {},
	"idVendor": {}, "idProduct": {}, "bcdDevice": {}, "version": {},
	"bDeviceClass": {}, "bDeviceSubClass": {}, "bDeviceProtocol": {},
	"bMaxPacketSize0": {}, "bNumConfigurations": {}, "bConfigurationValue": {},
	"bNumInterfaces": {}, "speed": {}, "manufacturer": {}, "product": {},
	"authorized": {}, "descriptors": {}, "uevent": {},
}

// rootHubDirProvider serves /sys/devices/platform/asl-usb/usb<B> (root hub attributes + <B>-<P> children).
type rootHubDirProvider struct {
	hub    *Hub
	busNum uint8
}

func (*rootHubDirProvider) rootHubFiles(bus *usbBusState) map[string]sys.DynamicEntry {
	minor := usbMinor(bus.busNum, 1)
	pid := uint16(0x0002)
	bcdUSB := uint16(0x0200)
	maxPkt0 := 64
	speed := "480"
	product := "ASL Virtual USB 2.0 Root Hub"
	if bus.superSpeed {
		pid = 0x0003
		bcdUSB = 0x0300
		maxPkt0 = 9
		speed = "5000"
		product = "ASL Virtual USB 3.0 Root Hub"
	}
	uevent := fmt.Sprintf(
		"MAJOR=%d\nMINOR=%d\nDEVNAME=bus/usb/%03d/001\nDEVTYPE=usb_device\nDRIVER=usb\nPRODUCT=%s\nTYPE=9/0/1\nBUSNUM=%03d\nDEVNUM=001\n",
		CharMajor, minor, bus.busNum, formatProductTriple(0x1d6b, pid, 0x0606), bus.busNum,
	)
	return map[string]sys.DynamicEntry{
		"subsystem":           {Name: "subsystem", Kind: sys.DynamicEntrySymlink, Gen: bus.gen, Target: "../../../../bus/usb"},
		"busnum":              {Name: "busnum", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(fmt.Sprintf("%d\n", bus.busNum))},
		"devnum":              {Name: "devnum", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("1\n")},
		"dev":                 {Name: "dev", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(fmt.Sprintf("%d:%d\n", CharMajor, minor))},
		"devpath":             {Name: "devpath", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("0\n")},
		"idVendor":            {Name: "idVendor", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("1d6b\n")},
		"idProduct":           {Name: "idProduct", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(fmt.Sprintf("%04x\n", pid))},
		"bcdDevice":           {Name: "bcdDevice", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("0606\n")},
		"version":             {Name: "version", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(formatUSBVersion(bcdUSB))},
		"bDeviceClass":        {Name: "bDeviceClass", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("09\n")},
		"bDeviceSubClass":     {Name: "bDeviceSubClass", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("00\n")},
		"bDeviceProtocol":     {Name: "bDeviceProtocol", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("01\n")},
		"bMaxPacketSize0":     {Name: "bMaxPacketSize0", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(fmt.Sprintf("%d\n", maxPkt0))},
		"bNumConfigurations":  {Name: "bNumConfigurations", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("1\n")},
		"bConfigurationValue": {Name: "bConfigurationValue", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("1\n")},
		"bNumInterfaces":      {Name: "bNumInterfaces", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(" 1\n")},
		"speed":               {Name: "speed", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(speed + "\n")},
		"manufacturer":        {Name: "manufacturer", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("ASL\n")},
		"product":             {Name: "product", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(product + "\n")},
		"authorized":          {Name: "authorized", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString("1\n")},
		"descriptors":         {Name: "descriptors", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticBytes(rootHubDescriptors(bus.busNum, bus.superSpeed))},
		"uevent":              {Name: "uevent", Kind: sys.DynamicEntryFile, Gen: bus.gen, Content: staticString(uevent)},
	}
}

func (p *rootHubDirProvider) EntryValid(name string, gen uint64) bool {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	bus, ok := p.hub.buses[p.busNum]
	if !ok {
		return false
	}
	if _, isAttr := rootHubStaticAttrNames[name]; isAttr {
		return bus.gen == gen
	}
	bNum, portNum, ok := parseDevPortName(name)
	if !ok || bNum != p.busNum {
		return false
	}
	for _, dev := range p.hub.devices {
		if dev.busNum == p.busNum && dev.portNum == portNum {
			return dev.gen == gen
		}
	}
	return false
}

func (p *rootHubDirProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	bus, ok := p.hub.buses[p.busNum]
	if !ok {
		return sys.DynamicEntry{}, false
	}
	if bNum, portNum, isDev := parseDevPortName(name); isDev && bNum == p.busNum {
		for _, dev := range p.hub.devices {
			if dev.busNum == p.busNum && dev.portNum == portNum {
				return sys.DynamicEntry{
					Name: name,
					Kind: sys.DynamicEntryDir,
					Gen:  dev.gen,
					Dir:  &deviceDirProvider{hub: p.hub, deviceID: dev.deviceID},
				}, true
			}
		}
		return sys.DynamicEntry{}, false
	}
	ent, ok := p.rootHubFiles(bus)[name]
	return ent, ok
}

func (p *rootHubDirProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	bus, ok := p.hub.buses[p.busNum]
	if !ok {
		return nil
	}
	files := p.rootHubFiles(bus)
	out := make([]sys.DynamicEntry, 0, len(files)+len(p.hub.devices))
	for _, ent := range files {
		out = append(out, ent)
	}
	for _, dev := range p.hub.devices {
		if dev.busNum == p.busNum {
			out = append(out, sys.DynamicEntry{
				Name: dev.sysfsName(),
				Kind: sys.DynamicEntryDir,
				Gen:  dev.gen,
				Dir:  &deviceDirProvider{hub: p.hub, deviceID: dev.deviceID},
			})
		}
	}
	return sortEntries(out)
}

// busUsbDevicesProvider serves symlinks under /sys/bus/usb/devices.
type busUsbDevicesProvider struct {
	hub *Hub
}

func (p *busUsbDevicesProvider) EntryValid(name string, gen uint64) bool {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	if busNum, ok := parseUsbBusName(name); ok {
		bus, exists := p.hub.buses[busNum]
		return exists && bus.gen == gen
	}
	if busNum, portNum, ok := parseDevPortName(name); ok {
		for _, dev := range p.hub.devices {
			if dev.busNum == busNum && dev.portNum == portNum {
				return dev.gen == gen
			}
		}
		return false
	}
	if busNum, portNum, cfgVal, ifaceNum, ok := parseIfaceName(name); ok {
		for _, dev := range p.hub.devices {
			if dev.busNum == busNum && dev.portNum == portNum {
				if dev.gen != gen {
					return false
				}
				for _, iface := range dev.interfaces {
					if iface.configValue == cfgVal && iface.ifaceNumber == ifaceNum {
						return true
					}
				}
				return false
			}
		}
	}
	return false
}

func (p *busUsbDevicesProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	if busNum, ok := parseUsbBusName(name); ok {
		bus, exists := p.hub.buses[busNum]
		if !exists {
			return sys.DynamicEntry{}, false
		}
		return sys.DynamicEntry{
			Name:   name,
			Kind:   sys.DynamicEntrySymlink,
			Gen:    bus.gen,
			Target: fmt.Sprintf("../../../devices/platform/%s/%s", platformUsbNodeName, name),
		}, true
	}
	if busNum, portNum, ok := parseDevPortName(name); ok {
		for _, dev := range p.hub.devices {
			if dev.busNum == busNum && dev.portNum == portNum {
				return sys.DynamicEntry{
					Name:   name,
					Kind:   sys.DynamicEntrySymlink,
					Gen:    dev.gen,
					Target: fmt.Sprintf("../../../devices/platform/%s/usb%d/%s", platformUsbNodeName, busNum, name),
				}, true
			}
		}
		return sys.DynamicEntry{}, false
	}
	if busNum, portNum, cfgVal, ifaceNum, ok := parseIfaceName(name); ok {
		for _, dev := range p.hub.devices {
			if dev.busNum == busNum && dev.portNum == portNum {
				for _, iface := range dev.interfaces {
					if iface.configValue == cfgVal && iface.ifaceNumber == ifaceNum {
						return sys.DynamicEntry{
							Name:   name,
							Kind:   sys.DynamicEntrySymlink,
							Gen:    dev.gen,
							Target: fmt.Sprintf("../../../devices/platform/%s/usb%d/%s/%s", platformUsbNodeName, busNum, dev.sysfsName(), name),
						}, true
					}
				}
			}
		}
	}
	return sys.DynamicEntry{}, false
}

func (p *busUsbDevicesProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	out := make([]sys.DynamicEntry, 0, len(p.hub.buses)+len(p.hub.devices)*2)
	for _, bus := range p.hub.buses {
		hubName := fmt.Sprintf("usb%d", bus.busNum)
		out = append(out, sys.DynamicEntry{
			Name:   hubName,
			Kind:   sys.DynamicEntrySymlink,
			Gen:    bus.gen,
			Target: fmt.Sprintf("../../../devices/platform/%s/%s", platformUsbNodeName, hubName),
		})
	}
	for _, dev := range p.hub.devices {
		hubName := fmt.Sprintf("usb%d", dev.busNum)
		devName := dev.sysfsName()
		out = append(out, sys.DynamicEntry{
			Name:   devName,
			Kind:   sys.DynamicEntrySymlink,
			Gen:    dev.gen,
			Target: fmt.Sprintf("../../../devices/platform/%s/%s/%s", platformUsbNodeName, hubName, devName),
		})
		for _, iface := range dev.interfaces {
			iname := dev.ifaceSysfsName(iface)
			out = append(out, sys.DynamicEntry{
				Name:   iname,
				Kind:   sys.DynamicEntrySymlink,
				Gen:    dev.gen,
				Target: fmt.Sprintf("../../../devices/platform/%s/%s/%s/%s", platformUsbNodeName, hubName, devName, iname),
			})
		}
	}
	return sortEntries(out)
}

// devCharUsbProvider merges dynamic 189:<minor> symlinks into /sys/dev/char.
type devCharUsbProvider struct {
	hub *Hub
}

func (p *devCharUsbProvider) EntryValid(name string, gen uint64) bool {
	busNum, devNum, ok := parseUsbCharMinor(name)
	if !ok {
		return false
	}
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	if devNum == 1 {
		bus, exists := p.hub.buses[busNum]
		return exists && bus.gen == gen
	}
	for _, dev := range p.hub.devices {
		if dev.busNum == busNum && dev.devNum == devNum {
			return dev.gen == gen
		}
	}
	return false
}

func (p *devCharUsbProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	busNum, devNum, ok := parseUsbCharMinor(name)
	if !ok {
		return sys.DynamicEntry{}, false
	}
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	if devNum == 1 {
		bus, exists := p.hub.buses[busNum]
		if !exists {
			return sys.DynamicEntry{}, false
		}
		return sys.DynamicEntry{
			Name:   name,
			Kind:   sys.DynamicEntrySymlink,
			Gen:    bus.gen,
			Target: fmt.Sprintf("../../devices/platform/%s/usb%d", platformUsbNodeName, bus.busNum),
		}, true
	}
	for _, dev := range p.hub.devices {
		if dev.busNum == busNum && dev.devNum == devNum {
			return sys.DynamicEntry{
				Name:   name,
				Kind:   sys.DynamicEntrySymlink,
				Gen:    dev.gen,
				Target: fmt.Sprintf("../../devices/platform/%s/usb%d/%s", platformUsbNodeName, dev.busNum, dev.sysfsName()),
			}, true
		}
	}
	return sys.DynamicEntry{}, false
}

func (p *devCharUsbProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	out := make([]sys.DynamicEntry, 0, len(p.hub.buses)+len(p.hub.devices))
	for _, bus := range p.hub.buses {
		name := fmt.Sprintf("%d:%d", CharMajor, usbMinor(bus.busNum, 1))
		out = append(out, sys.DynamicEntry{
			Name:   name,
			Kind:   sys.DynamicEntrySymlink,
			Gen:    bus.gen,
			Target: fmt.Sprintf("../../devices/platform/%s/usb%d", platformUsbNodeName, bus.busNum),
		})
	}
	for _, dev := range p.hub.devices {
		name := fmt.Sprintf("%d:%d", CharMajor, usbMinor(dev.busNum, dev.devNum))
		out = append(out, sys.DynamicEntry{
			Name:   name,
			Kind:   sys.DynamicEntrySymlink,
			Gen:    dev.gen,
			Target: fmt.Sprintf("../../devices/platform/%s/usb%d/%s", platformUsbNodeName, dev.busNum, dev.sysfsName()),
		})
	}
	return sortEntries(out)
}
