package boot

import (
	"context"
	"fmt"
	"io"
	"runtime"
	"runtime/pprof"
	"runtime/trace"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"gvisor.dev/gvisor/pkg/sentry/control/controlapi"
)

// Profile captures Go runtime data for this Sentry. CPU and trace own their
// process-wide slots in the Go runtime; the contention samplers are serialized here.
func (r *Runtime) Profile(ctx context.Context, request *hostedpb.ProfileRequest, out io.Writer) error {
	duration := time.Duration(request.GetDurationNanos())
	wait := func() error {
		timer := time.NewTimer(duration)
		defer timer.Stop()
		select {
		case <-timer.C:
			return ctx.Err()
		case <-ctx.Done():
			return ctx.Err()
		}
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	switch kind := request.GetKind(); kind {
	case hostedpb.ProfileRequest_CPU:
		if err := pprof.StartCPUProfile(out); err != nil {
			return err
		}
		defer pprof.StopCPUProfile()
		return wait()
	case hostedpb.ProfileRequest_HEAP:
		if err := wait(); err != nil {
			return err
		}
		runtime.GC()
		return pprof.WriteHeapProfile(out)
	case hostedpb.ProfileRequest_GOROUTINE:
		return pprof.Lookup("goroutine").WriteTo(out, 2)
	case hostedpb.ProfileRequest_BLOCK, hostedpb.ProfileRequest_MUTEX:
		return r.contentionProfile(kind, wait, out)
	case hostedpb.ProfileRequest_TRACE:
		if err := trace.Start(out); err != nil {
			return err
		}
		defer trace.Stop()
		r.rebuildTraceContexts()
		if err := wait(); err != nil {
			return err
		}
		r.rebuildTraceContexts()
		return nil
	default:
		return fmt.Errorf("sentry: 无效的 profile 类型 %d", kind)
	}
}

func (r *Runtime) contentionProfile(kind hostedpb.ProfileRequest_Kind, wait func() error, out io.Writer) error {
	lock, name := &r.blockProfile, "block"
	if kind == hostedpb.ProfileRequest_MUTEX {
		lock, name = &r.mutexProfile, "mutex"
	}
	if !lock.TryLock() {
		return fmt.Errorf("sentry: %s profile 正在采集", name)
	}
	defer lock.Unlock()
	var reset func()
	if kind == hostedpb.ProfileRequest_MUTEX {
		previous := runtime.SetMutexProfileFraction(controlapi.DefaultMutexProfileRate)
		reset = func() { runtime.SetMutexProfileFraction(previous) }
	} else {
		runtime.SetBlockProfileRate(controlapi.DefaultBlockProfileRate)
		reset = func() { runtime.SetBlockProfileRate(0) }
	}
	err := wait()
	reset()
	if err != nil {
		return err
	}
	return pprof.Lookup(name).WriteTo(out, 0)
}

func (r *Runtime) rebuildTraceContexts() {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.started && !r.exited && !r.closed.Load() {
		r.Kernel.RebuildTraceContexts()
	}
}
