//go:build android && arm64

package sentry

import (
	"context"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	"google.golang.org/protobuf/proto"
)

// ProcessesAsync 返回按 guest PID 排序的进程快照,使用共享 Protobuf 契约跨越 gomobile。
func (s *Sentry) ProcessesAsync(containerID string, cb goasync.BytesCompletion) goasync.CancelHandle {
	return goasync.RunBytes(cb, func(context.Context) ([]byte, error) {
		runtime, err := s.current()
		if err != nil {
			return nil, err
		}
		processes, err := runtime.ProcessesFor(s.runtimeContainerID(runtime, containerID))
		if err != nil {
			return nil, err
		}
		snapshot := &hostedpb.ProcessList{}
		for _, process := range processes {
			snapshot.Processes = append(snapshot.Processes, &hostedpb.ProcessInfo{
				Uid: uint32(process.UID), Pid: int32(process.PID), Ppid: int32(process.PPID),
				Pgid: int32(process.PGID), C: process.C, Tty: process.TTY,
				Stime: process.STime, Time: process.Time, Cmd: process.Cmd,
			})
		}
		return proto.Marshal(snapshot)
	})
}

// MemoryUsageAsync returns the gVisor accounting snapshot encoded as MemoryUsage.
func (s *Sentry) MemoryUsageAsync(full bool, cb goasync.BytesCompletion) goasync.CancelHandle {
	return goasync.RunBytes(cb, func(context.Context) ([]byte, error) {
		runtime, err := s.current()
		if err != nil {
			return nil, err
		}
		usage, err := runtime.MemoryUsage(full)
		if err != nil {
			return nil, err
		}
		return proto.Marshal(&hostedpb.MemoryUsage{
			Unknown: usage.Unknown, System: usage.System, Anonymous: usage.Anonymous,
			PageCache: usage.PageCache, Mapped: usage.Mapped, Tmpfs: usage.Tmpfs,
			Ramdiskfs: usage.Ramdiskfs, Total: usage.Total,
		})
	})
}

// StatsAsync returns one container sample encoded as ContainerStats.
func (s *Sentry) StatsAsync(containerID string, cb goasync.BytesCompletion) goasync.CancelHandle {
	return goasync.RunBytes(cb, func(context.Context) ([]byte, error) {
		runtime, err := s.current()
		if err != nil {
			return nil, err
		}
		stats, err := runtime.StatsFor(s.runtimeContainerID(runtime, containerID))
		if err != nil {
			return nil, err
		}
		snapshot := &hostedpb.ContainerStats{
			CpuUsageNanos:    stats.CPU.Usage.Total,
			MemoryUsageBytes: stats.Memory.Usage.Usage,
			PidsCurrent:      stats.Pids.Current,
		}
		for _, nic := range stats.NetworkInterfaces {
			snapshot.NetworkInterfaces = append(snapshot.NetworkInterfaces, &hostedpb.NetworkInterfaceStats{
				Name:    nic.Name,
				RxBytes: nic.RxBytes, RxPackets: nic.RxPackets,
				TxBytes: nic.TxBytes, TxPackets: nic.TxPackets,
			})
		}
		return proto.Marshal(snapshot)
	})
}
