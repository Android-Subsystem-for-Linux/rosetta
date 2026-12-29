//go:build linux || android

package vinput

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

// PopulateSysfs registers /sys/devices/virtual/input/input{0..6}/event{0..6},
// /sys/class/input/{input*,event*}, and /sys/dev/char/13:{64..70} inside the
// real SYSFS_MAGIC hierarchy so libudev and libinput discover all 7 devices.
func PopulateSysfs(custom *sys.CustomSysfs) {
	virtual := hostdev.EnsureVirtualSysfsDir(custom, "virtual")

	inputDirs := make(map[string]*sys.CustomDir, NumDevices)
	classLinks := make(map[string]string, NumDevices*2)

	specs := defaultDeviceSpecs()
	for _, sp := range specs {
		inName := fmt.Sprintf("input%d", sp.index)
		evName := fmt.Sprintf("event%d", sp.index)
		evHex := formatSysfsBitmap(sp.evBits)
		keyHex := formatSysfsBitmap(sp.keyBits)
		relHex := formatSysfsBitmap(sp.relBits)
		absHex := formatSysfsBitmap(sp.absBits)
		propHex := formatSysfsBitmap(sp.propBit)

		inputUevent := fmt.Sprintf(
			"PRODUCT=%x/%x/%x/1\nNAME=%q\nPHYS=%q\nPROP=%sEV=%sKEY=%sREL=%sABS=%sMODALIAS=input:b%04Xv%04Xp%04Xe0001-\n",
			busVirt, vendorID, sp.product, sp.name, sp.phys, propHex, evHex, keyHex, relHex, absHex,
			busVirt, vendorID, sp.product,
		)
		eventUevent := fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=input/%s\n", CharMajor, sp.minor, evName)

		inputDirs[inName] = &sys.CustomDir{
			Files: map[string]string{
				"name":       sp.name + "\n",
				"phys":       sp.phys + "\n",
				"uniq":       "\n",
				"properties": propHex,
				"uevent":     inputUevent,
			},
			Symlinks: map[string]string{
				"subsystem": "../../../../class/input",
			},
			Dirs: map[string]*sys.CustomDir{
				"id": {
					Files: map[string]string{
						"bustype": fmt.Sprintf("%04x\n", busVirt),
						"vendor":  fmt.Sprintf("%04x\n", vendorID),
						"product": fmt.Sprintf("%04x\n", sp.product),
						"version": "0001\n",
					},
				},
				"capabilities": {
					Files: map[string]string{
						"ev":  evHex,
						"key": keyHex,
						"rel": relHex,
						"abs": absHex,
						"msc": "0\n",
						"led": "0\n",
						"snd": "0\n",
						"ff":  "0\n",
						"sw":  "0\n",
					},
				},
				evName: {
					Files: map[string]string{
						"dev":    fmt.Sprintf("%d:%d\n", CharMajor, sp.minor),
						"uevent": eventUevent,
					},
					Symlinks: map[string]string{
						"subsystem": "../../../../../class/input",
						"device":    "../../" + inName,
					},
				},
			},
		}

		classLinks[inName] = "../../devices/virtual/input/" + inName
		classLinks[evName] = "../../devices/virtual/input/" + inName + "/" + evName
		custom.DevChar[fmt.Sprintf("%d:%d", CharMajor, sp.minor)] = "../../devices/virtual/input/" + inName + "/" + evName
	}

	virtual.Dirs["input"] = &sys.CustomDir{Dirs: inputDirs}
	custom.Class["input"] = &sys.CustomDir{Symlinks: classLinks}
}

// UdevEntries returns the /run/udev/data/c13:* records for all virtual input nodes.
func UdevEntries() map[string]string {
	specs := defaultDeviceSpecs()
	entries := make(map[string]string, len(specs))
	for _, sp := range specs {
		entries[fmt.Sprintf("c%d:%d", CharMajor, sp.minor)] = "I:1000000\n" +
			"E:ID_INPUT=1\n" +
			sp.udevProps +
			"E:ID_SEAT=seat0\n" +
			"G:seat\nG:uaccess\nQ:seat\nQ:uaccess\n"
	}
	return entries
}
