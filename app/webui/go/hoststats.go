package webui

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system/children/host"
)

func installHostStatsBridge(h Host) {
	if h == nil {
		host.SetMemoryInfoProvider(nil)
		host.SetProcessCPUProvider(nil)
		return
	}
	host.SetMemoryInfoProvider(func() (totalBytes, availBytes uint64, ok bool) {
		info := h.MemoryInfo()
		if info.TotalBytes <= 0 {
			return 0, 0, false
		}
		avail := max(info.AvailBytes, 0)
		return uint64(info.TotalBytes), uint64(avail), true
	})
	host.SetProcessCPUProvider(func() (pids []int32, clockTicks int64) {
		info := h.ProcessCPUInfo()
		return info.ProcessIDs, info.ClockTicks
	})
}
