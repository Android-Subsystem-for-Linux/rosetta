package engine

import (
	"context"
	"math"
	"slices"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"github.com/containerd/typeurl/v2"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

type cgroupWrite struct {
	controller, group, name, value string
}

type stubTaskHost struct {
	Host
	writes []cgroupWrite
}

func (h *stubTaskHost) WriteCgroupControlAsync(_, controller, groupPath, name, value string, cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		h.writes = append(h.writes, cgroupWrite{controller, groupPath, name, value})
		return nil
	})
}

func TestTaskUpdateWritesCgroupControlsAndUpdatesLimits(t *testing.T) {
	host := &stubTaskHost{}
	tk := &task{
		runtime:   &taskRuntime{host: host},
		id:        "c1",
		container: "moby:c1",
		limits:    limits{memory: math.MaxUint64, pids: math.MaxUint64},
	}

	memLimit := int64(64 << 20)
	memRes := int64(32 << 20)
	shares := uint64(512)
	period := uint64(100000)
	quota := int64(50000)
	pidsLimit := int64(24)

	anyRes, err := typeurl.MarshalAnyToProto(&specs.LinuxResources{
		Memory: &specs.LinuxMemory{Limit: &memLimit, Reservation: &memRes},
		CPU:    &specs.LinuxCPU{Shares: &shares, Period: &period, Quota: &quota, Cpus: "0-1", Mems: "0"},
		Pids:   &specs.LinuxPids{Limit: &pidsLimit},
	})
	if err != nil {
		t.Fatalf("MarshalAnyToProto: %v", err)
	}
	if err := tk.Update(context.Background(), anyRes, nil); err != nil {
		t.Fatalf("Update: %v", err)
	}

	want := []cgroupWrite{
		{"memory", "/moby:c1", "memory.limit_in_bytes", "67108864"},
		{"memory", "/moby:c1", "memory.soft_limit_in_bytes", "33554432"},
		{"cpu", "/moby:c1", "cpu.shares", "512"},
		{"cpu", "/moby:c1", "cpu.cfs_period_us", "100000"},
		{"cpu", "/moby:c1", "cpu.cfs_quota_us", "50000"},
		{"cpuset", "/moby:c1", "cpuset.cpus", "0-1"},
		{"cpuset", "/moby:c1", "cpuset.mems", "0"},
		{"pids", "/moby:c1", "pids.max", "24"},
	}
	if !slices.Equal(host.writes, want) {
		t.Fatalf("writes = %v, want %v", host.writes, want)
	}
	if tk.limits.memory != uint64(memLimit) || tk.limits.pids != uint64(pidsLimit) {
		t.Fatalf("limits = %+v, want memory=%d pids=%d", tk.limits, memLimit, pidsLimit)
	}

	// Clearing pids limit (-1) writes "max" and resets stats limit.
	host.writes = nil
	unlimited := int64(-1)
	clearAny, err := typeurl.MarshalAnyToProto(&specs.LinuxResources{
		Pids: &specs.LinuxPids{Limit: &unlimited},
	})
	if err != nil {
		t.Fatalf("MarshalAnyToProto clear: %v", err)
	}
	if err := tk.Update(context.Background(), clearAny, nil); err != nil {
		t.Fatalf("Update clear: %v", err)
	}
	wantClear := []cgroupWrite{{"pids", "/moby:c1", "pids.max", "4194304"}}
	if !slices.Equal(host.writes, wantClear) {
		t.Fatalf("clear writes = %v, want %v", host.writes, wantClear)
	}
	if tk.limits.pids != math.MaxUint64 {
		t.Fatalf("cleared pids limit = %d, want MaxUint64", tk.limits.pids)
	}
}
