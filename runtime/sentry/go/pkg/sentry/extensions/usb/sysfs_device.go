//go:build linux || android

package usb

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"slices"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

// rootHubDescriptors returns a canonical 18B device + 25B config/interface/endpoint
// binary descriptor blob for a synthetic USB 2.0/3.0 root hub.
func rootHubDescriptors(busNum uint8, superSpeed bool) []byte {
	bcdUSB := uint16(0x0200)
	pid := uint16(0x0002)
	maxPkt0 := uint8(64)
	if superSpeed {
		bcdUSB = 0x0300
		pid = 0x0003
		maxPkt0 = 9
	}
	var out [18 + 9 + 9 + 7]byte
	// Device descriptor (18B).
	out[0] = 18
	out[1] = 0x01
	binary.LittleEndian.PutUint16(out[2:4], bcdUSB)
	out[4] = 0x09 // USB_CLASS_HUB
	out[5] = 0x00
	out[6] = 0x01
	out[7] = maxPkt0
	binary.LittleEndian.PutUint16(out[8:10], 0x1d6b) // Linux Foundation
	binary.LittleEndian.PutUint16(out[10:12], pid)
	binary.LittleEndian.PutUint16(out[12:14], 0x0606)
	out[14] = 3
	out[15] = 2
	out[16] = 1
	out[17] = 1
	// Config descriptor (9B, wTotalLength = 25).
	out[18] = 9
	out[19] = 0x02
	binary.LittleEndian.PutUint16(out[20:22], 25)
	out[22] = 1
	out[23] = 1
	out[24] = 0
	out[25] = 0xe0 // self-powered + remote wakeup
	out[26] = 0
	// Interface descriptor (9B).
	out[27] = 9
	out[28] = 0x04
	out[29] = 0
	out[30] = 0
	out[31] = 1
	out[32] = 0x09 // HUB
	out[33] = 0x00
	out[34] = 0x00
	out[35] = 0
	// Interrupt IN status-change endpoint (7B).
	out[36] = 7
	out[37] = 0x05
	out[38] = 0x81
	out[39] = 0x03 // Interrupt
	binary.LittleEndian.PutUint16(out[40:42], 4)
	out[42] = 12
	_ = busNum
	return out[:]
}

func formatUSBVersion(bcdUSB uint16) string {
	major := int((bcdUSB>>12)&0xf)*10 + int((bcdUSB>>8)&0xf)
	minor := int((bcdUSB>>4)&0xf)*10 + int(bcdUSB&0xf)
	return fmt.Sprintf("%2d.%02d\n", major, minor)
}

func formatProductTriple(vid, pid, bcd uint16) string {
	return fmt.Sprintf("%x/%x/%x", vid, pid, bcd)
}

func staticBytes(data []byte) sys.DynamicContent {
	copied := bytes.Clone(data)
	return func(_ context.Context, buf *bytes.Buffer) error {
		buf.Write(copied)
		return nil
	}
}

func staticString(s string) sys.DynamicContent {
	return func(_ context.Context, buf *bytes.Buffer) error {
		buf.WriteString(s)
		return nil
	}
}

func sortEntries(entries []sys.DynamicEntry) []sys.DynamicEntry {
	slices.SortFunc(entries, func(a, b sys.DynamicEntry) int {
		if a.Name < b.Name {
			return -1
		}
		if a.Name > b.Name {
			return 1
		}
		return 0
	})
	return entries
}

var deviceStaticAttrNames = map[string]struct{}{
	"subsystem": {}, "busnum": {}, "devnum": {}, "dev": {}, "devpath": {},
	"idVendor": {}, "idProduct": {}, "bcdDevice": {}, "version": {},
	"bDeviceClass": {}, "bDeviceSubClass": {}, "bDeviceProtocol": {},
	"bMaxPacketSize0": {}, "bNumConfigurations": {}, "bConfigurationValue": {},
	"bNumInterfaces": {}, "speed": {}, "authorized": {}, "removable": {},
	"descriptors": {}, "uevent": {},
}

var ifaceStaticAttrNames = map[string]struct{}{
	"subsystem": {}, "bInterfaceNumber": {}, "bAlternateSetting": {},
	"bNumEndpoints": {}, "bInterfaceClass": {}, "bInterfaceSubClass": {},
	"bInterfaceProtocol": {}, "modalias": {}, "uevent": {},
}

// deviceDirProvider serves /sys/devices/platform/asl-usb/usb<B>/<B>-<P>.
type deviceDirProvider struct {
	hub      *Hub
	deviceID uint32
}

func (p *deviceDirProvider) dynFile(devID uint32, gen uint64, name string, fn func(*usbDeviceRecord, *bytes.Buffer) error) sys.DynamicEntry {
	return sys.DynamicEntry{
		Name: name,
		Kind: sys.DynamicEntryFile,
		Gen:  gen,
		Content: func(_ context.Context, buf *bytes.Buffer) error {
			p.hub.mu.RLock()
			live, ok := p.hub.devices[devID]
			if !ok {
				p.hub.mu.RUnlock()
				return linuxerr.ENODEV
			}
			err := fn(live, buf)
			p.hub.mu.RUnlock()
			return err
		},
	}
}

func (p *deviceDirProvider) buildCoreEntriesLocked(dev *usbDeviceRecord) map[string]sys.DynamicEntry {
	minor := usbMinor(dev.busNum, dev.devNum)
	devID := dev.deviceID
	gen := dev.gen
	f := func(name string, fn func(*usbDeviceRecord, *bytes.Buffer) error) sys.DynamicEntry {
		return p.dynFile(devID, gen, name, fn)
	}
	return map[string]sys.DynamicEntry{
		"subsystem": {Name: "subsystem", Kind: sys.DynamicEntrySymlink, Gen: gen, Target: "../../../../../bus/usb"},
		"busnum":    f("busnum", func(d *usbDeviceRecord, b *bytes.Buffer) error { fmt.Fprintf(b, "%d\n", d.busNum); return nil }),
		"devnum":    f("devnum", func(d *usbDeviceRecord, b *bytes.Buffer) error { fmt.Fprintf(b, "%d\n", d.devNum); return nil }),
		"dev": f("dev", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%d:%d\n", CharMajor, usbMinor(d.busNum, d.devNum))
			return nil
		}),
		"devpath":   f("devpath", func(d *usbDeviceRecord, b *bytes.Buffer) error { fmt.Fprintf(b, "%d\n", d.portNum); return nil }),
		"idVendor":  f("idVendor", func(d *usbDeviceRecord, b *bytes.Buffer) error { fmt.Fprintf(b, "%04x\n", d.vendorID); return nil }),
		"idProduct": f("idProduct", func(d *usbDeviceRecord, b *bytes.Buffer) error { fmt.Fprintf(b, "%04x\n", d.productID); return nil }),
		"bcdDevice": f("bcdDevice", func(d *usbDeviceRecord, b *bytes.Buffer) error { fmt.Fprintf(b, "%04x\n", d.bcdDevice); return nil }),
		"version":   f("version", func(d *usbDeviceRecord, b *bytes.Buffer) error { b.WriteString(formatUSBVersion(d.bcdUSB)); return nil }),
		"bDeviceClass": f("bDeviceClass", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%02x\n", d.deviceClass)
			return nil
		}),
		"bDeviceSubClass": f("bDeviceSubClass", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%02x\n", d.deviceSubclass)
			return nil
		}),
		"bDeviceProtocol": f("bDeviceProtocol", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%02x\n", d.deviceProtocol)
			return nil
		}),
		"bMaxPacketSize0": f("bMaxPacketSize0", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%d\n", d.maxPacketSize0)
			return nil
		}),
		"bNumConfigurations": f("bNumConfigurations", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%d\n", d.numConfigurations)
			return nil
		}),
		"bConfigurationValue": f("bConfigurationValue", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			if d.activeConfig != 0 {
				fmt.Fprintf(b, "%d\n", d.activeConfig)
			}
			return nil
		}),
		"bNumInterfaces": f("bNumInterfaces", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%2d\n", len(d.interfaces))
			return nil
		}),
		"speed": f("speed", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%s\n", speedString(d.speedCode))
			return nil
		}),
		"authorized":  {Name: "authorized", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString("1\n")},
		"removable":   {Name: "removable", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString("removable\n")},
		"descriptors": f("descriptors", func(d *usbDeviceRecord, b *bytes.Buffer) error { b.Write(d.rawDescriptors); return nil }),
		"uevent": {Name: "uevent", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(fmt.Sprintf(
			"MAJOR=%d\nMINOR=%d\nDEVNAME=bus/usb/%03d/%03d\nDEVTYPE=usb_device\nDRIVER=usb\nPRODUCT=%s\nTYPE=%d/%d/%d\nBUSNUM=%03d\nDEVNUM=%03d\n",
			CharMajor, minor, dev.busNum, dev.devNum,
			formatProductTriple(dev.vendorID, dev.productID, dev.bcdDevice),
			dev.deviceClass, dev.deviceSubclass, dev.deviceProtocol,
			dev.busNum, dev.devNum,
		))},
	}
}

func (p *deviceDirProvider) buildEntriesLocked(dev *usbDeviceRecord) map[string]sys.DynamicEntry {
	entries := p.buildCoreEntriesLocked(dev)
	devID := dev.deviceID
	gen := dev.gen
	if dev.manufacturer != "" {
		entries["manufacturer"] = p.dynFile(devID, gen, "manufacturer", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%s\n", d.manufacturer)
			return nil
		})
	}
	if dev.product != "" {
		entries["product"] = p.dynFile(devID, gen, "product", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%s\n", d.product)
			return nil
		})
	}
	if dev.serial != "" {
		entries["serial"] = p.dynFile(devID, gen, "serial", func(d *usbDeviceRecord, b *bytes.Buffer) error {
			fmt.Fprintf(b, "%s\n", d.serial)
			return nil
		})
	}
	for _, iface := range dev.interfaces {
		iname := dev.ifaceSysfsName(iface)
		entries[iname] = sys.DynamicEntry{
			Name: iname,
			Kind: sys.DynamicEntryDir,
			Gen:  gen,
			Dir: &ifaceDirProvider{
				hub:       p.hub,
				deviceID:  devID,
				ifaceNum:  iface.ifaceNumber,
				configVal: iface.configValue,
			},
		}
	}
	return entries
}

func (p *deviceDirProvider) EntryValid(name string, gen uint64) bool {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	dev, ok := p.hub.devices[p.deviceID]
	if !ok || dev.gen != gen {
		return false
	}
	if _, isCore := deviceStaticAttrNames[name]; isCore {
		return true
	}
	switch name {
	case "manufacturer":
		return dev.manufacturer != ""
	case "product":
		return dev.product != ""
	case "serial":
		return dev.serial != ""
	}
	busNum, portNum, cfgVal, ifaceNum, ok := parseIfaceName(name)
	if !ok || busNum != dev.busNum || portNum != dev.portNum {
		return false
	}
	for _, iface := range dev.interfaces {
		if iface.configValue == cfgVal && iface.ifaceNumber == ifaceNum {
			return true
		}
	}
	return false
}

func (p *deviceDirProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	dev, ok := p.hub.devices[p.deviceID]
	if !ok {
		return sys.DynamicEntry{}, false
	}
	ent, ok := p.buildEntriesLocked(dev)[name]
	return ent, ok
}

func (p *deviceDirProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	dev, ok := p.hub.devices[p.deviceID]
	if !ok {
		return nil
	}
	entries := p.buildEntriesLocked(dev)
	out := make([]sys.DynamicEntry, 0, len(entries))
	for _, ent := range entries {
		out = append(out, ent)
	}
	return sortEntries(out)
}

// ifaceDirProvider serves /sys/devices/platform/asl-usb/usb<B>/<B>-<P>/<B>-<P>:<cfg>.<iface>.
type ifaceDirProvider struct {
	hub       *Hub
	deviceID  uint32
	configVal uint8
	ifaceNum  uint8
}

func (p *ifaceDirProvider) findLocked() (*usbDeviceRecord, *usbIfaceRecord) {
	dev, ok := p.hub.devices[p.deviceID]
	if !ok {
		return nil, nil
	}
	for i := range dev.interfaces {
		if dev.interfaces[i].configValue == p.configVal && dev.interfaces[i].ifaceNumber == p.ifaceNum {
			return dev, &dev.interfaces[i]
		}
	}
	return nil, nil
}

func (*ifaceDirProvider) buildEntriesLocked(dev *usbDeviceRecord, iface *usbIfaceRecord) map[string]sys.DynamicEntry {
	gen := dev.gen
	modalias := fmt.Sprintf(
		"usb:v%04Xp%04Xd%04Xdc%02Xdsc%02Xdp%02Xic%02Xisc%02Xip%02Xin%02X",
		dev.vendorID, dev.productID, dev.bcdDevice,
		dev.deviceClass, dev.deviceSubclass, dev.deviceProtocol,
		iface.ifaceClass, iface.ifaceSubclass, iface.ifaceProtocol, iface.ifaceNumber,
	)
	uevent := fmt.Sprintf(
		"DEVTYPE=usb_interface\nPRODUCT=%s\nTYPE=%d/%d/%d\nINTERFACE=%d/%d/%d\nMODALIAS=%s\n",
		formatProductTriple(dev.vendorID, dev.productID, dev.bcdDevice),
		dev.deviceClass, dev.deviceSubclass, dev.deviceProtocol,
		iface.ifaceClass, iface.ifaceSubclass, iface.ifaceProtocol,
		modalias,
	)
	out := map[string]sys.DynamicEntry{
		"subsystem":          {Name: "subsystem", Kind: sys.DynamicEntrySymlink, Gen: gen, Target: "../../../../../../bus/usb"},
		"bInterfaceNumber":   {Name: "bInterfaceNumber", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(fmt.Sprintf("%02x\n", iface.ifaceNumber))},
		"bAlternateSetting":  {Name: "bAlternateSetting", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(fmt.Sprintf("%2d\n", iface.altSetting))},
		"bNumEndpoints":      {Name: "bNumEndpoints", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(fmt.Sprintf("%02x\n", iface.numEndpoints))},
		"bInterfaceClass":    {Name: "bInterfaceClass", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(fmt.Sprintf("%02x\n", iface.ifaceClass))},
		"bInterfaceSubClass": {Name: "bInterfaceSubClass", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(fmt.Sprintf("%02x\n", iface.ifaceSubclass))},
		"bInterfaceProtocol": {Name: "bInterfaceProtocol", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(fmt.Sprintf("%02x\n", iface.ifaceProtocol))},
		"modalias":           {Name: "modalias", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(modalias + "\n")},
		"uevent":             {Name: "uevent", Kind: sys.DynamicEntryFile, Gen: gen, Content: staticString(uevent)},
	}
	if iface.ifaceName != "" {
		out["interface"] = sys.DynamicEntry{
			Name:    "interface",
			Kind:    sys.DynamicEntryFile,
			Gen:     gen,
			Content: staticString(iface.ifaceName + "\n"),
		}
	}
	return out
}

func (p *ifaceDirProvider) EntryValid(name string, gen uint64) bool {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	dev, iface := p.findLocked()
	if dev == nil || iface == nil || dev.gen != gen {
		return false
	}
	if _, isCore := ifaceStaticAttrNames[name]; isCore {
		return true
	}
	return name == "interface" && iface.ifaceName != ""
}

func (p *ifaceDirProvider) Lookup(_ context.Context, name string) (sys.DynamicEntry, bool) {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	dev, iface := p.findLocked()
	if dev == nil || iface == nil {
		return sys.DynamicEntry{}, false
	}
	ent, ok := p.buildEntriesLocked(dev, iface)[name]
	return ent, ok
}

func (p *ifaceDirProvider) List(_ context.Context) []sys.DynamicEntry {
	p.hub.mu.RLock()
	defer p.hub.mu.RUnlock()
	dev, iface := p.findLocked()
	if dev == nil || iface == nil {
		return nil
	}
	entries := p.buildEntriesLocked(dev, iface)
	out := make([]sys.DynamicEntry, 0, len(entries))
	for _, ent := range entries {
		out = append(out, ent)
	}
	return sortEntries(out)
}
