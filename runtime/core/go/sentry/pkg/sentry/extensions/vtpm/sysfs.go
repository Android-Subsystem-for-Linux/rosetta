//go:build linux || android

package vtpm

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

// PopulateSysfs exposes /sys/devices/virtual/tpm/tpm0 (with tpm_version_major=2),
// /sys/devices/virtual/tpmrm/tpmrm0, /sys/class/{tpm,tpmrm}, and /sys/dev/char
// entries so tpm2-tss, systemd, and libudev discover the TPM 2.0 device.
func (d *Device) PopulateSysfs(custom *sys.CustomSysfs) {
	virtual := hostdev.EnsureVirtualSysfsDir(custom, "virtual")

	rawDev := fmt.Sprintf("%d:%d", RawMajor, RawMinor)
	rawUevent := fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=tpm0\n", RawMajor, RawMinor)

	virtual.Dirs["tpm"] = &sys.CustomDir{
		Dirs: map[string]*sys.CustomDir{
			"tpm0": {
				Files: map[string]string{
					"dev":               rawDev + "\n",
					"uevent":            rawUevent,
					"tpm_version_major": "2\n",
				},
				Symlinks: map[string]string{
					"subsystem": "../../../../class/tpm",
				},
			},
		},
	}
	custom.Class["tpm"] = &sys.CustomDir{
		Symlinks: map[string]string{
			"tpm0": "../../devices/virtual/tpm/tpm0",
		},
	}
	custom.DevChar[rawDev] = "../../devices/virtual/tpm/tpm0"

	if d.rmMajor != 0 {
		rmDev := fmt.Sprintf("%d:%d", d.rmMajor, RMMinor)
		rmUevent := fmt.Sprintf("MAJOR=%d\nMINOR=%d\nDEVNAME=tpmrm0\n", d.rmMajor, RMMinor)
		virtual.Dirs["tpmrm"] = &sys.CustomDir{
			Dirs: map[string]*sys.CustomDir{
				"tpmrm0": {
					Files: map[string]string{
						"dev":    rmDev + "\n",
						"uevent": rmUevent,
					},
					Symlinks: map[string]string{
						"subsystem": "../../../../class/tpmrm",
					},
				},
			},
		}
		custom.Class["tpmrm"] = &sys.CustomDir{
			Symlinks: map[string]string{
				"tpmrm0": "../../devices/virtual/tpmrm/tpmrm0",
			},
		}
		custom.DevChar[rmDev] = "../../devices/virtual/tpmrm/tpmrm0"
	}
}
