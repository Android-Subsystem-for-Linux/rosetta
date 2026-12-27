// Package host collects Android-tolerant host metrics, disk stats, and sensor temperatures.
package host

import (
	"cmp"
	"context"
	"os"
	"path/filepath"
	"runtime"
	"sync"
	"sync/atomic"
	"time"

	"github.com/shirou/gopsutil/v4/host"
	"github.com/shirou/gopsutil/v4/load"
	"github.com/shirou/gopsutil/v4/mem"
	"github.com/shirou/gopsutil/v4/net"
	"golang.org/x/sys/unix"

	kit "kit.getarcane.app"
	"kit.getarcane.app/cache"

	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/paths"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/system"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

// MemoryInfoProvider returns total and available RAM bytes supplied by the Android host.
type MemoryInfoProvider func() (totalBytes, availBytes uint64, ok bool)

var memoryInfoProvider atomic.Pointer[MemoryInfoProvider]

// SetMemoryInfoProvider registers the optional host callback used before falling back to /proc/meminfo.
func SetMemoryInfoProvider(fn MemoryInfoProvider) {
	if fn == nil {
		memoryInfoProvider.Store(nil)
		return
	}
	memoryInfoProvider.Store(&fn)
}

type (
	Service struct {
		appCtx             context.Context
		settingsService    *settingsInternal.SettingsService
		diskUsagePathCache *cache.Cache[struct{}, string]
		gpuMonitor         atomic.Pointer[system.GPUMonitor]
		static             struct {
			hostname string
			cpuCount int
			once     sync.Once
		}
		gpuMonitorOnce sync.Once
	}

	ServiceParams struct {
		Ctx             context.Context
		SettingsService *settingsInternal.SettingsService
	}
)

func NewService(p ServiceParams) *Service {
	return &Service{
		appCtx:             p.Ctx,
		settingsService:    p.SettingsService,
		diskUsagePathCache: &cache.Cache[struct{}, string]{Capacity: 1, TTL: 5 * time.Minute},
	}
}

func (s *Service) gpu() *system.GPUMonitor {
	s.gpuMonitorOnce.Do(func() {
		newGPUMonitor := func() *system.GPUMonitor {
			return system.NewGPUMonitor(s.settingsService.GetBoolSetting(s.appCtx, "gpuMonitoringEnabled"), s.settingsService.GetStringSetting(s.appCtx, "gpuType"))
		}
		s.gpuMonitor.Store(newGPUMonitor())
		context.AfterFunc(s.appCtx, s.settingsService.SubscribeSettingsChanges([]string{"gpuMonitoringEnabled", "gpuType"}, func([]types.SettingUpdate) {
			s.gpuMonitor.Store(newGPUMonitor())
		}))
	})
	return s.gpuMonitor.Load()
}

// Collect samples host resources using Android-SELinux-safe sources.
func (s *Service) Collect(ctx context.Context, cpuUsage float64) types.SystemStats {
	s.static.once.Do(func() {
		hostInfo, _ := host.Info()
		s.static.cpuCount = max(runtime.NumCPU(), 1)
		s.static.hostname = kit.FromPtr(hostInfo).Hostname
	})

	memUsed, memTotal := readMemoryStats()

	diskUsagePath, found, err := s.diskUsagePathCache.GetOrLoad(struct{}{}, func(struct{}) (string, bool, error) {
		configured := s.settingsService.GetSettingsConfig().DiskUsagePath.Value
		fallback := cmp.Or(paths.DefaultDataDir(), "/")
		return cmp.Or(configured, fallback), true, nil
	})
	mainPath := kit.Ternary(err != nil || !found, cmp.Or(paths.DefaultDataDir(), "/"), diskUsagePath)
	disks := readHostDisks(mainPath)
	var diskUsed, diskTotal uint64
	for _, d := range disks {
		diskUsed += d.UsedBytes
		diskTotal += d.TotalBytes
	}

	var gpuStats []types.GPUStats
	if monitor := s.gpu(); monitor != nil && monitor.Enabled() {
		if stats, statsErr := monitor.Stats(ctx); statsErr == nil {
			gpuStats = stats
		}
	}

	loadAvg, _ := load.AvgWithContext(ctx)
	rxBytes, txBytes := readNetworkCounters(ctx)
	temps := s.Temperatures(ctx)

	return types.SystemStats{ //exhaustruct:enforce
		CPUUsage:          cpuUsage,
		MemoryUsage:       memUsed,
		MemoryTotal:       memTotal,
		DiskUsage:         diskUsed,
		DiskTotal:         diskTotal,
		Disks:             disks,
		CPUTemperature:    temps.CPUTemperature,
		MemoryTemperature: temps.MemoryTemperature,
		DiskTemperature:   temps.DiskTemperature,
		CPUCount:          s.static.cpuCount,
		Architecture:      runtime.GOARCH,
		Platform:          runtime.GOOS,
		Hostname:          s.static.hostname,
		GPUCount:          len(gpuStats),
		GPUs:              gpuStats,
		LoadAverage1:      kit.FromPtr(loadAvg).Load1,
		LoadAverage5:      kit.FromPtr(loadAvg).Load5,
		LoadAverage15:     kit.FromPtr(loadAvg).Load15,
		NetworkRxBytes:    rxBytes,
		NetworkTxBytes:    txBytes,
		SampledAt:         time.Now(),
	}
}

func readMemoryStats() (used, total uint64) {
	if fnPtr := memoryInfoProvider.Load(); fnPtr != nil {
		if totalBytes, availBytes, ok := (*fnPtr)(); ok && totalBytes > 0 {
			if availBytes > totalBytes {
				availBytes = totalBytes
			}
			return totalBytes - availBytes, totalBytes
		}
	}
	if memInfo, err := mem.VirtualMemory(); err == nil && memInfo != nil {
		return memInfo.Used, memInfo.Total
	}
	return 0, 0
}

// readHostDisks uses unix.Statfs directly on mainPath so Android /apex/* and dm-* mounts are not scanned.
func readHostDisks(mainPath string) []types.HostDiskUsage {
	if mainPath == "" {
		mainPath = "/"
	}
	var st unix.Statfs_t
	if err := unix.Statfs(mainPath, &st); err != nil {
		if mainPath == "/" {
			return nil
		}
		mainPath = "/"
		if err = unix.Statfs(mainPath, &st); err != nil {
			return nil
		}
	}
	blockSize := uint64(max(st.Bsize, 0))
	total := st.Blocks * blockSize
	avail := st.Bavail * blockSize
	if total == 0 {
		return nil
	}
	if avail > total {
		avail = total
	}
	return []types.HostDiskUsage{{
		Mountpoint: mainPath,
		UsedBytes:  total - avail,
		TotalBytes: total,
	}}
}

func readNetworkCounters(ctx context.Context) (uint64, uint64) {
	netDir := filepath.Join(cmp.Or(os.Getenv("HOST_PROC"), "/proc"), "1", "net")
	counters, err := net.IOCountersByFileWithContext(ctx, true, filepath.Join(netDir, "dev"))
	if err != nil {
		counters, err = net.IOCountersWithContext(ctx, true)
	}
	if err != nil {
		return 0, 0
	}
	stacked := stackedInterfaces(netDir)
	var rx, tx uint64
	for _, counter := range counters {
		if isVirtualInterface(counter.Name) || stacked[counter.Name] {
			continue
		}
		rx += counter.BytesRecv
		tx += counter.BytesSent
	}
	return rx, tx
}
