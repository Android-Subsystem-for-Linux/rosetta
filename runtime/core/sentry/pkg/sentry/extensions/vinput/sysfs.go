//go:build linux || android

package vinput

import (
	"fmt"

	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

// PopulateSysfs registers /sys/devices/virtual/input/input{0..3}/event{0..3},
// /sys/class/input/{input*,event*}, and /sys/dev/char/13:{64..67} inside the
// real SYSFS_MAGIC hierarchy so libudev and libinput discover all 4 devices.
func PopulateSysfs(custom *sys.CustomSysfs) {
	if custom.Devices == nil {
		custom.Devices = make(map[string]*sys.CustomDir)
	}
	virtual := custom.Devices["virtual"]
	if virtual == nil {
		virtual = &sys.CustomDir{}
		custom.Devices["virtual"] = virtual
	}
	if virtual.Dirs == nil {
		virtual.Dirs = make(map[string]*sys.CustomDir)
	}

	inputDirs := make(map[string]*sys.CustomDir, NumDevices)
	classLinks := make(map[string]string, NumDevices*2)
	if custom.DevChar == nil {
		custom.DevChar = make(map[string]string)
	}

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
	if custom.Class == nil {
		custom.Class = make(map[string]*sys.CustomDir)
	}
	custom.Class["input"] = &sys.CustomDir{Symlinks: classLinks}
}
