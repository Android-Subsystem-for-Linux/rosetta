package host

import (
	"bytes"
	"cmp"
	"context"
	"errors"
	"math"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/shirou/gopsutil/v4/cpu"
)

const (
	defaultClockTicks     = 100
	minProcessSampleDelta = 50 * time.Millisecond
	onlineCPUsPath        = "/sys/devices/system/cpu/online"

	// Field offsets after the last ')' of comm in /proc/<pid>/stat (proc(5)):
	// field 3 (state) is index 0 -> field 14 (utime)=11, field 15 (stime)=12, field 22 (starttime)=19.
	procStatUtimeIndex     = 11
	procStatStimeIndex     = 12
	procStatStartTimeIndex = 19
)

// ProcessCPUProvider returns same-UID process IDs supplied by the Android host
// and the kernel USER_HZ clock tick rate (<= 0 falls back to 100 Hz).
type ProcessCPUProvider func() (pids []int32, clockTicks int64)

var (
	processCPUProvider       atomic.Pointer[ProcessCPUProvider]
	defaultProcessCPUSampler = newProcessCPUSampler()
)

// SetProcessCPUProvider registers the optional host callback used when /proc/stat is unreadable.
func SetProcessCPUProvider(fn ProcessCPUProvider) {
	if fn == nil {
		processCPUProvider.Store(nil)
	} else {
		processCPUProvider.Store(&fn)
	}
	defaultProcessCPUSampler.reset()
}

// ReadCPUTimes reads cumulative host CPU times from /proc/stat, falling back to
// same-UID /proc/<pid>/stat aggregation when Android SELinux blocks /proc/stat.
func ReadCPUTimes(ctx context.Context) (cpu.TimesStat, error) {
	if times, err := cpu.TimesWithContext(ctx, false); err == nil && len(times) > 0 {
		return times[0], nil
	}
	return defaultProcessCPUSampler.times(ctx)
}

// CPUBusyPercent is the share of non-idle CPU time between two cumulative readings.
func CPUBusyPercent(previous, current cpu.TimesStat) float64 {
	pct, _ := cpuBusyPercentDelta(previous, current)
	return pct
}

func cpuBusyPercentDelta(previous, current cpu.TimesStat) (float64, bool) {
	previousBusy, previousTotal := cpuTotals(previous)
	currentBusy, currentTotal := cpuTotals(current)
	if currentTotal <= previousTotal {
		return 0, false
	}
	return min(max((currentBusy-previousBusy)/(currentTotal-previousTotal)*100, 0), 100), true
}

func cpuTotals(t cpu.TimesStat) (busy, total float64) {
	// Guest time is already part of User on Linux.
	total = t.User + t.System + t.Idle + t.Nice + t.Iowait + t.Irq + t.Softirq + t.Steal
	return total - t.Idle - t.Iowait, total
}

// CPUPercentSampler computes CPU utilization percentages across successive calls
// using ReadCPUTimes (supporting both /proc/stat and the Android same-UID fallback).
type CPUPercentSampler struct {
	mu        sync.Mutex
	hasLast   bool
	last      cpu.TimesStat
	readTimes func(context.Context) (cpu.TimesStat, error)
}

// NewCPUPercentSampler creates a sampler backed by ReadCPUTimes.
func NewCPUPercentSampler() *CPUPercentSampler {
	return &CPUPercentSampler{readTimes: ReadCPUTimes}
}

// Read measures CPU utilization over interval, or since the previous call when interval <= 0.
func (s *CPUPercentSampler) Read(ctx context.Context, interval time.Duration) (float64, bool) {
	if interval > 0 {
		before, err := s.readTimes(ctx)
		if err != nil {
			return 0, false
		}
		timer := time.NewTimer(interval)
		defer timer.Stop()
		select {
		case <-ctx.Done():
			return 0, false
		case <-timer.C:
		}
		after, err := s.readTimes(ctx)
		if err != nil {
			return 0, false
		}
		s.mu.Lock()
		s.last = after
		s.hasLast = true
		s.mu.Unlock()
		return cpuBusyPercentDelta(before, after)
	}

	cur, err := s.readTimes(ctx)
	if err != nil {
		return 0, false
	}

	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.hasLast {
		s.last = cur
		s.hasLast = true
		return 0, false
	}
	pct, ok := cpuBusyPercentDelta(s.last, cur)
	if !ok {
		return 0, false
	}
	s.last = cur
	return pct, true
}

type (
	procKey struct {
		pid       int32
		startTime uint64
	}

	procTicks struct {
		utime uint64
		stime uint64
	}

	processCPUSampler struct {
		mu            sync.Mutex
		initialized   bool
		lastAt        time.Time
		hasBootTicks  bool
		lastBootTicks uint64
		prev          map[procKey]procTicks
		cumUserSec    float64
		cumSysSec     float64
		cumIdleSec    float64
	}
)

func newProcessCPUSampler() *processCPUSampler {
	return &processCPUSampler{}
}

func (s *processCPUSampler) reset() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.initialized = false
	s.lastAt = time.Time{}
	s.hasBootTicks = false
	s.lastBootTicks = 0
	s.prev = nil
	s.cumUserSec = 0
	s.cumSysSec = 0
	s.cumIdleSec = 0
}

func (s *processCPUSampler) currentTimesLocked() cpu.TimesStat {
	return cpu.TimesStat{
		CPU:    "cpu-total",
		User:   s.cumUserSec,
		System: s.cumSysSec,
		Idle:   s.cumIdleSec,
	}
}

func (s *processCPUSampler) times(ctx context.Context) (cpu.TimesStat, error) {
	if err := ctx.Err(); err != nil {
		return cpu.TimesStat{}, err
	}

	s.mu.Lock()
	defer s.mu.Unlock()

	now := time.Now()
	if s.initialized && now.Sub(s.lastAt) < minProcessSampleDelta {
		return s.currentTimesLocked(), nil
	}

	pids, clkTck := listHostProcesses()
	if clkTck <= 0 {
		clkTck = defaultClockTicks
	}

	current := collectProcStats(pids)
	if len(current) == 0 {
		return cpu.TimesStat{}, errors.New("no readable /proc/<pid>/stat files")
	}

	bootTicks, hasBootTicks := readBootTicks(clkTck)
	return s.advanceLocked(now, bootTicks, hasBootTicks, readOnlineCPUCount(), clkTck, current), nil
}

func (s *processCPUSampler) advanceLocked(
	now time.Time,
	bootTicks uint64,
	hasBootTicks bool,
	cpus int,
	clkTck int64,
	current map[procKey]procTicks,
) cpu.TimesStat {
	if s.initialized && now.Sub(s.lastAt) < minProcessSampleDelta {
		return s.currentTimesLocked()
	}
	if !s.initialized {
		s.initialized = true
		s.lastAt = now
		s.lastBootTicks = bootTicks
		s.hasBootTicks = hasBootTicks
		s.prev = current
		return s.currentTimesLocked()
	}

	deltaUserTicks, deltaSysTicks := s.diffTicksLocked(current, clkTck)
	dt := now.Sub(s.lastAt).Seconds()
	deltaTotalSec := dt * float64(max(cpus, 1))
	deltaUserSec := float64(deltaUserTicks) / float64(clkTck)
	deltaSysSec := float64(deltaSysTicks) / float64(clkTck)
	if deltaBusySec := deltaUserSec + deltaSysSec; deltaBusySec > deltaTotalSec && deltaBusySec > 0 {
		scale := deltaTotalSec / deltaBusySec
		deltaUserSec *= scale
		deltaSysSec *= scale
	}
	deltaIdleSec := max(deltaTotalSec-deltaUserSec-deltaSysSec, 0)

	s.cumUserSec += deltaUserSec
	s.cumSysSec += deltaSysSec
	s.cumIdleSec += deltaIdleSec
	s.lastAt = now
	s.lastBootTicks = bootTicks
	s.hasBootTicks = hasBootTicks
	s.prev = current
	return s.currentTimesLocked()
}

func collectProcStats(pids []int32) map[procKey]procTicks {
	current := make(map[procKey]procTicks, len(pids))
	for _, pid := range pids {
		if pid <= 0 {
			continue
		}
		raw, err := readProcStatFile(pid)
		if err != nil {
			continue
		}
		utime, stime, startTime, ok := parseProcStat(raw)
		if !ok {
			continue
		}
		current[procKey{pid: pid, startTime: startTime}] = procTicks{
			utime: utime,
			stime: stime,
		}
	}
	return current
}

func (s *processCPUSampler) diffTicksLocked(current map[procKey]procTicks, clkTck int64) (deltaUser, deltaSys uint64) {
	grace := uint64(clkTck)
	for key, cur := range current {
		if prev, ok := s.prev[key]; ok {
			if cur.utime > prev.utime {
				deltaUser += cur.utime - prev.utime
			}
			if cur.stime > prev.stime {
				deltaSys += cur.stime - prev.stime
			}
			continue
		}
		// Only count ticks from an unseen process when CLOCK_BOOTTIME confirms it started
		// within this sample window, avoiding fake spikes from transiently omitted old PIDs.
		if s.hasBootTicks && (key.startTime >= s.lastBootTicks || s.lastBootTicks-key.startTime <= grace) {
			deltaUser += cur.utime
			deltaSys += cur.stime
		}
	}
	return deltaUser, deltaSys
}

func listHostProcesses() ([]int32, int64) {
	var pids []int32
	var clkTck int64
	if fnPtr := processCPUProvider.Load(); fnPtr != nil {
		pids, clkTck = (*fnPtr)()
	}
	selfPID := int32(os.Getpid())
	seen := make(map[int32]struct{}, len(pids)+1)
	out := make([]int32, 0, len(pids)+1)
	for _, pid := range pids {
		if pid <= 0 {
			continue
		}
		if _, dup := seen[pid]; dup {
			continue
		}
		seen[pid] = struct{}{}
		out = append(out, pid)
	}
	if _, ok := seen[selfPID]; !ok && selfPID > 0 {
		out = append(out, selfPID)
	}
	return out, clkTck
}

func readProcStatFile(pid int32) ([]byte, error) {
	procRoot := cmp.Or(os.Getenv("HOST_PROC"), "/proc")
	return os.ReadFile(filepath.Join(procRoot, strconv.FormatInt(int64(pid), 10), "stat"))
}

func parseProcStat(raw []byte) (utime, stime, startTime uint64, ok bool) {
	idx := bytes.LastIndexByte(raw, ')')
	if idx < 0 || idx+1 >= len(raw) {
		return 0, 0, 0, false
	}
	fields := bytes.Fields(raw[idx+1:])
	if len(fields) <= procStatStartTimeIndex {
		return 0, 0, 0, false
	}
	var err error
	if utime, err = strconv.ParseUint(string(fields[procStatUtimeIndex]), 10, 64); err != nil {
		return 0, 0, 0, false
	}
	if stime, err = strconv.ParseUint(string(fields[procStatStimeIndex]), 10, 64); err != nil {
		return 0, 0, 0, false
	}
	if startTime, err = strconv.ParseUint(string(fields[procStatStartTimeIndex]), 10, 64); err != nil {
		return 0, 0, 0, false
	}
	return utime, stime, startTime, true
}

func readOnlineCPUCount() int {
	if raw, err := os.ReadFile(onlineCPUsPath); err == nil {
		if count, ok := parseOnlineCPUCount(string(raw)); ok {
			return count
		}
	}
	return max(runtime.NumCPU(), 1)
}

func parseOnlineCPUCount(raw string) (int, bool) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return 0, false
	}
	var count uint64
	for part := range strings.SplitSeq(trimmed, ",") {
		if part == "" {
			return 0, false
		}
		first, last, isRange := strings.Cut(part, "-")
		if !isRange {
			last = first
		}
		low, err := strconv.ParseUint(first, 10, 32)
		if err != nil {
			return 0, false
		}
		high, err := strconv.ParseUint(last, 10, 32)
		if err != nil || high < low {
			return 0, false
		}
		count += high - low + 1
	}
	if count == 0 || count > uint64(math.MaxInt) {
		return 0, false
	}
	return int(count), true
}

func readBootTicks(clkTck int64) (uint64, bool) {
	if clkTck <= 0 {
		return 0, false
	}
	ns, ok := readBootTimeNanos()
	if !ok || ns < 0 {
		return 0, false
	}
	sec := uint64(ns / int64(time.Second))
	rem := uint64(ns % int64(time.Second))
	return sec*uint64(clkTck) + (rem*uint64(clkTck))/uint64(time.Second), true
}
