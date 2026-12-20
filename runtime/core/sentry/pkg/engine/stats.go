package engine

import (
	"context"
	"fmt"
	"math"
	"strconv"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	statsv2 "github.com/containerd/cgroups/v3/cgroup2/stats"
	"github.com/containerd/containerd/v2/core/runtime"
	"github.com/containerd/containerd/v2/pkg/protobuf/types"
	"github.com/containerd/typeurl/v2"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/types/known/structpb"
)

// limits are the cgroup limits of a task, math.MaxUint64 for none, as cgroup
// v2 reports "max".
type limits struct {
	memory uint64
	pids   uint64
}

func specLimits(spec *specs.Spec) limits {
	l := limits{memory: math.MaxUint64, pids: math.MaxUint64}
	if spec.Linux == nil || spec.Linux.Resources == nil {
		return l
	}
	resources := spec.Linux.Resources
	if resources.Memory != nil && resources.Memory.Limit != nil && *resources.Memory.Limit > 0 {
		l.memory = uint64(*resources.Memory.Limit)
	}
	if resources.Pids != nil && resources.Pids.Limit != nil && *resources.Pids.Limit > 0 {
		l.pids = uint64(*resources.Pids.Limit)
	}
	return l
}

// Stats returns the cgroup v2 metrics of the container, as runc's shim does
// on a cgroup v2 host, from the Sentry's sample.
func (t *task) Stats(ctx context.Context) (*types.Any, error) {
	encoded, err := goasync.AwaitBytes(ctx, func(cb goasync.BytesCompletion) goasync.CancelHandle {
		return t.runtime.host.StatsAsync(t.container, cb)
	})
	if err != nil {
		return nil, fmt.Errorf("task %s: stats: %w", t.id, err)
	}
	var sample hostedpb.ContainerStats
	if err := proto.Unmarshal(encoded, &sample); err != nil {
		return nil, fmt.Errorf("task %s: stats: %w", t.id, err)
	}
	t.mu.Lock()
	limits := t.limits
	t.mu.Unlock()
	return typeurl.MarshalAnyToProto(&statsv2.Metrics{
		CPU:    &statsv2.CPUStat{UsageUsec: sample.GetCpuUsageNanos() / 1000},
		Memory: &statsv2.MemoryStat{Usage: sample.GetMemoryUsageBytes(), UsageLimit: limits.memory},
		Pids:   &statsv2.PidsStat{Current: sample.GetPidsCurrent(), Limit: limits.pids},
	})
}

// Pids lists the processes of the container by guest PID. Each process info
// is a google.protobuf.Struct with the "ps -ef" columns, which docker top
// shows on android, see the moby fork.
func (t *task) Pids(ctx context.Context) ([]runtime.ProcessInfo, error) {
	encoded, err := goasync.AwaitBytes(ctx, func(cb goasync.BytesCompletion) goasync.CancelHandle {
		return t.runtime.host.ProcessesAsync(t.container, cb)
	})
	if err != nil {
		return nil, fmt.Errorf("task %s: listing processes: %w", t.id, err)
	}
	var list hostedpb.ProcessList
	if err := proto.Unmarshal(encoded, &list); err != nil {
		return nil, fmt.Errorf("task %s: listing processes: %w", t.id, err)
	}
	infos := make([]runtime.ProcessInfo, 0, len(list.GetProcesses()))
	for _, p := range list.GetProcesses() {
		info, err := structpb.NewStruct(map[string]any{
			"UID":   strconv.FormatUint(uint64(p.GetUid()), 10),
			"PID":   strconv.Itoa(int(p.GetPid())),
			"PPID":  strconv.Itoa(int(p.GetPpid())),
			"C":     strconv.Itoa(int(p.GetC())),
			"STIME": p.GetStime(),
			"TTY":   p.GetTty(),
			"TIME":  p.GetTime(),
			"CMD":   p.GetCmd(),
		})
		if err != nil {
			return nil, err
		}
		infos = append(infos, runtime.ProcessInfo{Pid: uint32(p.GetPid()), Info: info})
	}
	return infos, nil
}
