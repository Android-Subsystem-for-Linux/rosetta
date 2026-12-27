package engine

import (
	"context"
	"fmt"
	"math"
	"os"
	"strconv"
	"sync"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	eventstypes "github.com/containerd/containerd/api/events"
	runcoptions "github.com/containerd/containerd/api/types/runc/options"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/containerd/containerd/v2/core/runtime"
	"github.com/containerd/containerd/v2/pkg/namespaces"
	_ "github.com/containerd/containerd/v2/pkg/oci" // Registers specs.LinuxResources with typeurl.
	"github.com/containerd/containerd/v2/pkg/protobuf"
	"github.com/containerd/containerd/v2/pkg/protobuf/types"
	"github.com/containerd/errdefs"
	"github.com/containerd/typeurl/v2"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

// task is a containerd task backed by one ASL container. Its init process
// is the container's init; the stdio FIFOs that dockerd created are opened at
// creation, as a shim opens them, and handed to the container at start.
type task struct {
	runtime          *taskRuntime
	namespace        string
	id               string
	container        string
	sandbox          string
	pidTarget        string
	ipcTarget        string
	io               runtime.IO
	checkpoint       string
	removeCheckpoint bool
	limits           limits
	audioEnabled     bool
	graphicsEnabled  bool

	eventMu sync.Mutex // serializes published task events; always acquired before mu

	mu            sync.Mutex
	stdio         []int
	pty           *terminalIO
	status        runtime.Status
	creating      bool
	starting      bool
	deleting      bool
	deleted       bool
	pendingExit   bool
	exitPublished bool
	pid           uint32
	exit          *runtime.Exit
	exited        chan struct{}
	execs         map[string]*execProcess
}

var _ runtime.Task = (*task)(nil)

// encodeRootfs converts the snapshot mounts of a task to a hosted Rootfs.
func encodeRootfs(mounts []mount.Mount) ([]byte, error) {
	rootfs := &hostedpb.Rootfs{}
	for _, m := range mounts {
		rootfs.Mounts = append(rootfs.Mounts, &hostedpb.Mount{Type: m.Type, Source: m.Source, Options: m.Options})
	}
	return proto.Marshal(rootfs)
}

func (t *task) create(ctx context.Context, spec, rootfs []byte, consoleSize *specs.Box) error {
	var (
		stdio []int
		pty   *terminalIO
		err   error
	)
	if t.io.Terminal {
		pty, stdio, err = openTerminal(t.io, consoleSize)
	} else {
		stdio, err = openStdio(t.io)
	}
	if err != nil {
		return err
	}
	// As with runc, the task has a PID from creation: libnetwork names the
	// task's network namespace by it before the task starts.
	pid, err := t.runtime.host.Create(ctx, t.container, t.sandbox, t.pidTarget, t.ipcTarget, string(spec), rootfs)
	if err != nil {
		closeAll(stdio)
		if pty != nil {
			pty.close()
		}
		return err
	}
	t.mu.Lock()
	t.stdio, t.pty, t.pid = stdio, pty, uint32(pid)
	t.mu.Unlock()
	return nil
}

// openStdio opens the FIFOs of a task's stdio, or /dev/null for a stream
// without one. dockerd opens its ends first: the readers of stdout and stderr
// before creating the task, and the writer of stdin as soon as a reader
// appears, so these opens do not wait for long.
func openStdio(io runtime.IO) ([]int, error) {
	var stdio []int
	for _, stream := range []struct {
		path string
		flag int
	}{{io.Stdin, unix.O_RDONLY}, {io.Stdout, unix.O_WRONLY}, {io.Stderr, unix.O_WRONLY}} {
		path := stream.path
		if path == "" {
			path = os.DevNull
		}
		fd, err := unix.Open(path, stream.flag|unix.O_CLOEXEC, 0)
		if err != nil {
			closeAll(stdio)
			return nil, fmt.Errorf("opening stdio %s: %w", path, err)
		}
		stdio = append(stdio, fd)
	}
	return stdio, nil
}

func closeAll(fds []int) {
	for _, fd := range fds {
		_ = unix.Close(fd)
	}
}

func (t *task) ID() string { return t.id }

func (t *task) Namespace() string { return t.namespace }

func (t *task) PID(context.Context) (uint32, error) {
	return t.pidOf(), nil
}

// pidOf returns the Sentry PID, which also stands for exec processes: their
// guest PIDs mean nothing on Android.
func (t *task) pidOf() uint32 {
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.pid
}

func (t *task) State(context.Context) (runtime.State, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	state := runtime.State{
		Status:   t.status,
		Pid:      t.pid,
		Stdin:    t.io.Stdin,
		Stdout:   t.io.Stdout,
		Stderr:   t.io.Stderr,
		Terminal: t.io.Terminal,
	}
	if t.exit != nil {
		state.ExitStatus = t.exit.Status
		state.ExitedAt = t.exit.Timestamp
	}
	return state, nil
}

func (t *task) Start(ctx context.Context) error {
	t.mu.Lock()
	if t.starting || t.status != runtime.CreatedStatus || len(t.stdio) != 3 {
		t.mu.Unlock()
		return fmt.Errorf("task %s is not created: %w", t.id, errdefs.ErrFailedPrecondition)
	}
	t.starting = true
	stdio, pty := t.stdio, t.pty
	t.stdio = nil
	t.mu.Unlock()
	var (
		pid int64
		err error
	)
	if err = ctx.Err(); err != nil {
		closeAll(stdio)
		if t.checkpoint != "" {
			t.cleanupCheckpoint()
		}
	} else if t.checkpoint != "" {
		pid, err = t.runtime.host.Restore(ctx, t.container, t.checkpoint, int64(stdio[0]), int64(stdio[1]), int64(stdio[2]))
		t.cleanupCheckpoint()
	} else {
		pid, err = t.runtime.host.Start(ctx, t.container, int64(stdio[0]), int64(stdio[1]), int64(stdio[2]))
	}
	if err != nil {
		if pty != nil {
			pty.close()
		}
		t.setExited(255, time.Now())
		return fmt.Errorf("task %s: %w", t.id, err)
	}
	t.mu.Lock()
	t.pid = uint32(pid)
	if t.exit != nil && t.exit.Pid == 0 {
		t.exit.Pid = uint32(pid)
	}
	// The container can exit before Start returns.
	exited := t.exit != nil
	if !exited {
		t.status = runtime.RunningStatus
	}
	t.mu.Unlock()
	if pty != nil {
		if exited {
			pty.close()
		} else {
			pty.start(func(sig int32) error {
				return t.runtime.host.SignalForeground(t.container, sig)
			})
		}
	}
	t.eventMu.Lock()
	t.runtime.publish(ctx, runtime.TaskStartEventTopic, &eventstypes.TaskStart{ContainerID: t.id, Pid: uint32(pid)})
	t.mu.Lock()
	t.starting = false
	pending := t.takePendingExitLocked()
	t.mu.Unlock()
	if pending != nil {
		t.killExecs(pending.Timestamp)
		t.publishExitLocked(pending)
	}
	t.eventMu.Unlock()
	return nil
}

func (t *task) Kill(_ context.Context, signal uint32, all bool) error {
	t.mu.Lock()
	finished := t.exit != nil
	t.mu.Unlock()
	if finished {
		return fmt.Errorf("task %s: process already finished: %w", t.id, errdefs.ErrNotFound)
	}
	return t.runtime.host.Signal(t.container, int32(signal), all)
}

func (t *task) Wait(ctx context.Context) (*runtime.Exit, error) {
	select {
	case <-t.exited:
		t.mu.Lock()
		defer t.mu.Unlock()
		return t.exit, nil
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

// finishCreate publishes TaskCreate and flushes any init exit that raced with Create.
func (t *task) finishCreate(ctx context.Context) {
	t.eventMu.Lock()
	t.runtime.publish(ctx, runtime.TaskCreateEventTopic, &eventstypes.TaskCreate{
		ContainerID: t.id,
		IO: &eventstypes.TaskIO{
			Stdin:    t.io.Stdin,
			Stdout:   t.io.Stdout,
			Stderr:   t.io.Stderr,
			Terminal: t.io.Terminal,
		},
	})
	t.mu.Lock()
	t.creating = false
	pending := t.takePendingExitLocked()
	t.mu.Unlock()
	if pending != nil {
		t.killExecs(pending.Timestamp)
		t.publishExitLocked(pending)
	}
	t.eventMu.Unlock()
}

// recordExit records init's exit once and reports whether the caller should
// publish TaskExit immediately (false when deferred behind Create/Start or deleted).
func (t *task) recordExit(status uint32, at time.Time) (*runtime.Exit, bool) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.exit != nil {
		return t.exit, false
	}
	t.exit = &runtime.Exit{Pid: t.pid, Status: status, Timestamp: at}
	t.status = runtime.StoppedStatus
	closeAll(t.stdio)
	t.stdio = nil
	close(t.exited)
	if t.creating || t.starting {
		t.pendingExit = true
		return t.exit, false
	}
	if t.deleted {
		return t.exit, false
	}
	return t.exit, true
}

// takePendingExitLocked returns any exit deferred during Create/Start.
// Caller must hold t.mu.
func (t *task) takePendingExitLocked() *runtime.Exit {
	if !t.pendingExit || t.deleted {
		return nil
	}
	t.pendingExit = false
	return t.exit
}

// publishExitLocked publishes TaskExit once unless the task was already deleted.
// Caller must hold t.eventMu and not t.mu.
func (t *task) publishExitLocked(exit *runtime.Exit) {
	t.mu.Lock()
	if t.deleted || t.exitPublished {
		t.mu.Unlock()
		return
	}
	t.exitPublished = true
	t.mu.Unlock()
	ctx := namespaces.WithNamespace(context.Background(), t.namespace)
	t.runtime.publish(ctx, runtime.TaskExitEventTopic, &eventstypes.TaskExit{
		ContainerID: t.id,
		ID:          t.id,
		Pid:         exit.Pid,
		ExitStatus:  exit.Status,
		ExitedAt:    protobuf.ToTimestamp(exit.Timestamp),
	})
}

// setExited records the exit once without publishing TaskExit (used by failed Start and Delete).
func (t *task) setExited(status uint32, at time.Time) *runtime.Exit {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.starting = false
	t.pendingExit = false
	if t.exit != nil {
		return t.exit
	}
	t.exit = &runtime.Exit{Pid: t.pid, Status: status, Timestamp: at}
	t.status = runtime.StoppedStatus
	closeAll(t.stdio)
	t.stdio = nil
	close(t.exited)
	return t.exit
}

func (t *task) beginDelete() bool {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.deleting {
		return false
	}
	t.deleting = true
	return true
}

func (t *task) abortDelete() {
	t.mu.Lock()
	t.deleting = false
	t.mu.Unlock()
}

// exitOrNow returns the exit of a deleted task, which may not have started.
func (t *task) exitOrNow() *runtime.Exit {
	return t.setExited(0, time.Now())
}

func (t *task) Pause(ctx context.Context) error {
	if err := t.runtime.host.Pause(ctx, t.container); err != nil {
		return err
	}
	t.eventMu.Lock()
	defer t.eventMu.Unlock()
	if t.setStatusIfAlive(runtime.PausedStatus) {
		t.runtime.publish(ctx, runtime.TaskPausedEventTopic, &eventstypes.TaskPaused{ContainerID: t.id})
	}
	return nil
}

func (t *task) Resume(ctx context.Context) error {
	if err := t.runtime.host.Resume(ctx, t.container); err != nil {
		return err
	}
	t.eventMu.Lock()
	defer t.eventMu.Unlock()
	if t.setStatusIfAlive(runtime.RunningStatus) {
		t.runtime.publish(ctx, runtime.TaskResumedEventTopic, &eventstypes.TaskResumed{ContainerID: t.id})
	}
	return nil
}

// setStatusIfAlive updates task status unless deleted or exited.
// Caller must hold t.eventMu and not t.mu.
func (t *task) setStatusIfAlive(status runtime.Status) bool {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.deleted || t.exit != nil {
		return false
	}
	t.status = status
	return true
}

// CloseIO closes the stdin side of a terminal task. Non-terminal tasks hold
// the stdin FIFO directly and read EOF once dockerd closes its end.
func (t *task) CloseIO(context.Context) error {
	t.mu.Lock()
	pty := t.pty
	t.mu.Unlock()
	if pty != nil {
		pty.closeStdin()
	}
	return nil
}

func (t *task) ResizePty(_ context.Context, size runtime.ConsoleSize) error {
	t.mu.Lock()
	pty, running := t.pty, t.status == runtime.RunningStatus
	t.mu.Unlock()
	if pty == nil {
		return fmt.Errorf("task %s has no terminal: %w", t.id, errdefs.ErrFailedPrecondition)
	}
	if err := pty.resize(size); err != nil {
		return fmt.Errorf("task %s: resizing pty: %w", t.id, err)
	}
	if running {
		// The process may have exited concurrently; the winsize is already set.
		_ = t.runtime.host.SignalForeground(t.container, int32(unix.SIGWINCH))
	}
	return nil
}

func (t *task) closePTY() {
	t.mu.Lock()
	pty := t.pty
	t.mu.Unlock()
	if pty != nil {
		pty.waitAndClose()
	}
}

func (t *task) cleanupCheckpoint() {
	if t.removeCheckpoint && t.checkpoint != "" {
		_ = os.RemoveAll(t.checkpoint)
	}
}

func (t *task) Checkpoint(ctx context.Context, path string, opts *types.Any) error {
	leaveRunning := false
	if opts != nil {
		v, err := typeurl.UnmarshalAny(opts)
		if err != nil {
			return fmt.Errorf("task %s: decoding checkpoint options: %w", t.id, err)
		}
		if cpOpts, ok := v.(*runcoptions.CheckpointOptions); ok {
			leaveRunning = !cpOpts.Exit
		}
	}
	if err := t.runtime.host.Checkpoint(ctx, t.container, path, leaveRunning); err != nil {
		return fmt.Errorf("task %s: checkpoint: %w", t.id, err)
	}
	if !leaveRunning {
		// Wait until init's exit event has been observed so an immediate
		// restore does not race with stopping the container.
		select {
		case <-t.exited:
		case <-ctx.Done():
			return ctx.Err()
		}
	}
	return nil
}

func (t *task) Update(ctx context.Context, resources *types.Any, _ map[string]string) error {
	if resources == nil {
		return nil
	}
	v, err := typeurl.UnmarshalAny(resources)
	if err != nil {
		return fmt.Errorf("task %s: decoding update resources: %w", t.id, err)
	}
	res, ok := v.(*specs.LinuxResources)
	if !ok {
		return fmt.Errorf("task %s: unsupported update resources %T: %w", t.id, v, errdefs.ErrInvalidArgument)
	}
	return t.applyResources(ctx, res)
}

func (t *task) applyResources(ctx context.Context, res *specs.LinuxResources) error {
	group := "/" + t.container
	write := func(controller, name, value string) error {
		return t.runtime.host.WriteCgroupControl(ctx, t.container, controller, group, name, value)
	}
	if mem := res.Memory; mem != nil {
		if mem.Limit != nil {
			limit := *mem.Limit
			val := strconv.FormatInt(limit, 10)
			statsLimit := uint64(limit)
			if limit <= 0 {
				val = strconv.FormatInt(math.MaxInt64, 10)
				statsLimit = math.MaxUint64
			}
			if err := write("memory", "memory.limit_in_bytes", val); err != nil {
				return fmt.Errorf("task %s: updating memory limit: %w", t.id, err)
			}
			t.mu.Lock()
			t.limits.memory = statsLimit
			t.mu.Unlock()
		}
		if mem.Reservation != nil {
			val := strconv.FormatInt(*mem.Reservation, 10)
			if *mem.Reservation <= 0 {
				val = strconv.FormatInt(math.MaxInt64, 10)
			}
			if err := write("memory", "memory.soft_limit_in_bytes", val); err != nil {
				return fmt.Errorf("task %s: updating memory reservation: %w", t.id, err)
			}
		}
	}
	if cpu := res.CPU; cpu != nil {
		if cpu.Shares != nil {
			if err := write("cpu", "cpu.shares", strconv.FormatUint(*cpu.Shares, 10)); err != nil {
				return fmt.Errorf("task %s: updating cpu shares: %w", t.id, err)
			}
		}
		if cpu.Period != nil {
			if err := write("cpu", "cpu.cfs_period_us", strconv.FormatUint(*cpu.Period, 10)); err != nil {
				return fmt.Errorf("task %s: updating cpu period: %w", t.id, err)
			}
		}
		if cpu.Quota != nil {
			if err := write("cpu", "cpu.cfs_quota_us", strconv.FormatInt(*cpu.Quota, 10)); err != nil {
				return fmt.Errorf("task %s: updating cpu quota: %w", t.id, err)
			}
		}
		if cpu.Cpus != "" {
			if err := write("cpuset", "cpuset.cpus", cpu.Cpus); err != nil {
				return fmt.Errorf("task %s: updating cpuset.cpus: %w", t.id, err)
			}
		}
		if cpu.Mems != "" {
			if err := write("cpuset", "cpuset.mems", cpu.Mems); err != nil {
				return fmt.Errorf("task %s: updating cpuset.mems: %w", t.id, err)
			}
		}
	}
	if pids := res.Pids; pids != nil && pids.Limit != nil {
		val := "max"
		statsLimit := uint64(math.MaxUint64)
		if *pids.Limit > 0 {
			val = strconv.FormatInt(*pids.Limit, 10)
			statsLimit = uint64(*pids.Limit)
		}
		if err := write("pids", "pids.max", val); err != nil {
			return fmt.Errorf("task %s: updating pids limit: %w", t.id, err)
		}
		t.mu.Lock()
		t.limits.pids = statsLimit
		t.mu.Unlock()
	}
	return nil
}
