package engine

import (
	"context"
	"math"
	"slices"
	"testing"

	runcoptions "github.com/containerd/containerd/api/types/runc/options"
	"github.com/containerd/typeurl/v2"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

type cgroupWrite struct {
	controller, group, name, value string
}

type stubTaskHost struct {
	Host
	writes         []cgroupWrite
	checkpointPath string
	leaveRunning   bool
	onCheckpoint   func()
}

func (h *stubTaskHost) WriteCgroupControl(_, controller, groupPath, name, value string) error {
	h.writes = append(h.writes, cgroupWrite{controller, groupPath, name, value})
	return nil
}

func (h *stubTaskHost) Checkpoint(_, imagePath string, leaveRunning bool) error {
	h.checkpointPath = imagePath
	h.leaveRunning = leaveRunning
	if h.onCheckpoint != nil {
		h.onCheckpoint()
	}
	return nil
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

func TestTaskCheckpointMapsExitOptionToLeaveRunning(t *testing.T) {
	host := &stubTaskHost{}
	exited := make(chan struct{})
	host.onCheckpoint = func() { close(exited) }
	tk := &task{
		runtime:   &taskRuntime{host: host},
		id:        "c1",
		container: "moby:c1",
		exited:    exited,
	}

	optsExit, err := typeurl.MarshalAnyToProto(&runcoptions.CheckpointOptions{Exit: true})
	if err != nil {
		t.Fatalf("marshal opts: %v", err)
	}
	if err := tk.Checkpoint(context.Background(), "/tmp/cp1", optsExit); err != nil {
		t.Fatalf("Checkpoint exit=true: %v", err)
	}
	if host.checkpointPath != "/tmp/cp1" || host.leaveRunning {
		t.Fatalf("got path=%q leaveRunning=%v, want /tmp/cp1 false", host.checkpointPath, host.leaveRunning)
	}

	host.onCheckpoint = nil
	tk.exited = make(chan struct{})
	optsLeave, err := typeurl.MarshalAnyToProto(&runcoptions.CheckpointOptions{Exit: false})
	if err != nil {
		t.Fatalf("marshal opts: %v", err)
	}
	if err := tk.Checkpoint(context.Background(), "/tmp/cp2", optsLeave); err != nil {
		t.Fatalf("Checkpoint exit=false: %v", err)
	}
	if host.checkpointPath != "/tmp/cp2" || !host.leaveRunning {
		t.Fatalf("got path=%q leaveRunning=%v, want /tmp/cp2 true", host.checkpointPath, host.leaveRunning)
	}
}
