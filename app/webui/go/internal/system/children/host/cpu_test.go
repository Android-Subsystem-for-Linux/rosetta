package host

import (
	"context"
	"fmt"
	"testing"
	"time"

	"github.com/go-openapi/testify/v2/require"
	"github.com/shirou/gopsutil/v4/cpu"
)

func formatFakeProcStat(pid int32, comm string, utime, stime, startTime uint64) []byte {
	// Fields after comm: state(3), ppid(4)..cmajflt(13) = 11 fields, utime(14), stime(15),
	// cutime(16)..itrealvalue(21) = 6 fields, starttime(22), vsize(23), rss(24).
	return fmt.Appendf(
		nil,
		"%d (%s) S 1 1 1 0 -1 4194304 0 0 0 0 %d %d 0 0 20 0 4 0 %d 1024 128\n",
		pid, comm, utime, stime, startTime,
	)
}

func TestParseProcStat(t *testing.T) {
	utime, stime, startTime, ok := parseProcStat(formatFakeProcStat(42, "rosetta (main) :e0", 123, 45, 9876))
	require.True(t, ok)
	require.Equal(t, uint64(123), utime)
	require.Equal(t, uint64(45), stime)
	require.Equal(t, uint64(9876), startTime)

	_, _, _, ok = parseProcStat([]byte("42 (incomplete) S 1 2 3"))
	require.False(t, ok)
}

func TestParseOnlineCPUCount(t *testing.T) {
	count, ok := parseOnlineCPUCount("0-7\n")
	require.True(t, ok)
	require.Equal(t, 8, count)

	count, ok = parseOnlineCPUCount("0-3,6-7")
	require.True(t, ok)
	require.Equal(t, 6, count)

	count, ok = parseOnlineCPUCount("0")
	require.True(t, ok)
	require.Equal(t, 1, count)

	_, ok = parseOnlineCPUCount("")
	require.False(t, ok)
	_, ok = parseOnlineCPUCount("3-1")
	require.False(t, ok)
}

func TestProcessCPUSamplerLifecycleAndIndependentConsumers(t *testing.T) {
	ctx := t.Context()
	now := time.Unix(1_000, 0)
	bootTicks := uint64(50_000)
	current := map[procKey]procTicks{
		{pid: 100, startTime: 10_000}: {utime: 500, stime: 100},
		{pid: 200, startTime: 12_000}: {utime: 2_000, stime: 500},
	}

	sampler := newProcessCPUSampler()
	sample := func(context.Context) (cpu.TimesStat, error) {
		return sampler.advanceLocked(now, bootTicks, true, 4, 100, current), nil
	}
	wsPercent := &CPUPercentSampler{readTimes: sample}

	// Sample 0 establishes baseline; first percent call returns ok=false without a prior window.
	metricsBase, err := sample(ctx)
	require.NoError(t, err)
	_, ok := wsPercent.Read(ctx, 0)
	require.False(t, ok)

	// Advance 2s on 4 CPUs (8.0 CPU-seconds = 800 ticks capacity):
	// - pid 100: +60u +20s = 80 ticks
	// - pid 200: +100u +20s = 120 ticks
	// - pid 300 (new container started after lastBootTicks=50_000): +180u +20s = 200 ticks
	// - pid 400 (old process missed on sample 0, startTime=5_000 < 50_000): ignored on first sighting
	// Total busy = 400 ticks / 800 ticks = 50%.
	now = now.Add(2 * time.Second)
	bootTicks += 200
	current = map[procKey]procTicks{
		{pid: 100, startTime: 10_000}: {utime: 560, stime: 120},
		{pid: 200, startTime: 12_000}: {utime: 2_100, stime: 520},
		{pid: 300, startTime: 50_100}: {utime: 180, stime: 20},
		{pid: 400, startTime: 5_000}:  {utime: 9_999, stime: 1_000},
	}

	pct, ok := wsPercent.Read(ctx, 0)
	require.True(t, ok)
	require.InDelta(t, 50.0, pct, 0.01)

	// Coalesced call within minProcessSampleDelta does not emit a fake 0% drop.
	now = now.Add(10 * time.Millisecond)
	_, ok = wsPercent.Read(ctx, 0)
	require.False(t, ok)

	// Advance to an exact 2s mark after the previous accepted sample: pid 300 exits, pid 200 is reused
	// with a new startTime and 160 ticks, pid 400 contributes normal delta (+40 ticks). Total busy = 200 / 800 = 25%.
	now = now.Add(2*time.Second - 10*time.Millisecond)
	bootTicks += 200
	current = map[procKey]procTicks{
		{pid: 100, startTime: 10_000}: {utime: 560, stime: 120},
		{pid: 200, startTime: 50_300}: {utime: 120, stime: 40},
		{pid: 400, startTime: 5_000}:  {utime: 10_039, stime: 1_000},
	}

	pct, ok = wsPercent.Read(ctx, 0)
	require.True(t, ok)
	require.InDelta(t, 25.0, pct, 0.01)

	// An independent consumer spanning both 2s windows sees the exact 4s average: (50% + 25%) / 2 = 37.5%.
	metricsEnd, err := sample(ctx)
	require.NoError(t, err)
	require.InDelta(t, 37.5, CPUBusyPercent(metricsBase, metricsEnd), 0.1)

	// Over-capacity tick rounding clamps cleanly to 100%.
	now = now.Add(1 * time.Second)
	bootTicks += 100
	current = map[procKey]procTicks{
		{pid: 100, startTime: 10_000}: {utime: 1_560, stime: 120},
		{pid: 200, startTime: 50_300}: {utime: 120, stime: 40},
		{pid: 400, startTime: 5_000}:  {utime: 10_039, stime: 1_000},
	}
	pct, ok = wsPercent.Read(ctx, 0)
	require.True(t, ok)
	require.InDelta(t, 100.0, pct, 0.01)
}
