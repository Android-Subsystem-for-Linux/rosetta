package engine

import (
	"context"
	"fmt"
	"os"
	"sync"
	"time"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	eventstypes "github.com/containerd/containerd/api/events"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/containerd/containerd/v2/core/runtime"
	"github.com/containerd/containerd/v2/pkg/protobuf/types"
	"github.com/containerd/errdefs"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

// task is a containerd task backed by one Rosetta container. Its init process
// is the container's init; the stdio FIFOs that dockerd created are opened at
// creation, as a shim opens them, and handed to the container at start.
type task struct {
	runtime   *taskRuntime
	namespace string
	id        string
	container string
	io        runtime.IO

	mu     sync.Mutex
	stdio  []int
	status runtime.Status
	pid    uint32
	exit   *runtime.Exit
	exited chan struct{}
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

func (t *task) create(spec, rootfs []byte) error {
	stdio, err := openStdio(t.io)
	if err != nil {
		return err
	}
	// As with runc, the task has a PID from creation: libnetwork names the
	// task's network namespace by it before the task starts.
	pid, err := t.runtime.host.Create(t.container, string(spec), rootfs)
	if err != nil {
		closeAll(stdio)
		return err
	}
	t.mu.Lock()
	t.stdio, t.pid = stdio, uint32(pid)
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
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.pid, nil
}

func (t *task) State(context.Context) (runtime.State, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	state := runtime.State{
		Status: t.status,
		Pid:    t.pid,
		Stdin:  t.io.Stdin,
		Stdout: t.io.Stdout,
		Stderr: t.io.Stderr,
	}
	if t.exit != nil {
		state.ExitStatus = t.exit.Status
		state.ExitedAt = t.exit.Timestamp
	}
	return state, nil
}

func (t *task) Start(ctx context.Context) error {
	t.mu.Lock()
	if t.status != runtime.CreatedStatus {
		t.mu.Unlock()
		return fmt.Errorf("task %s is not created: %w", t.id, errdefs.ErrFailedPrecondition)
	}
	stdio := t.stdio
	t.stdio = nil
	t.mu.Unlock()
	pid, err := t.runtime.host.Start(t.container, int64(stdio[0]), int64(stdio[1]), int64(stdio[2]))
	if err != nil {
		return fmt.Errorf("task %s: %w", t.id, err)
	}
	t.mu.Lock()
	t.pid = uint32(pid)
	// The container can exit before Start returns.
	if t.exit == nil {
		t.status = runtime.RunningStatus
	}
	t.mu.Unlock()
	t.runtime.publish(ctx, runtime.TaskStartEventTopic, &eventstypes.TaskStart{ContainerID: t.id, Pid: uint32(pid)})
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

// setExited records the exit once and reports whether this call did.
func (t *task) setExited(status uint32, at time.Time) (*runtime.Exit, bool) {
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
	return t.exit, true
}

// exitOrNow returns the exit of a deleted task, which may not have started.
func (t *task) exitOrNow() *runtime.Exit {
	exit, _ := t.setExited(0, time.Now())
	return exit
}

func (t *task) Pause(ctx context.Context) error {
	if err := t.runtime.host.Pause(t.container); err != nil {
		return err
	}
	t.setStatus(runtime.PausedStatus)
	t.runtime.publish(ctx, runtime.TaskPausedEventTopic, &eventstypes.TaskPaused{ContainerID: t.id})
	return nil
}

func (t *task) Resume(ctx context.Context) error {
	if err := t.runtime.host.Resume(t.container); err != nil {
		return err
	}
	t.setStatus(runtime.RunningStatus)
	t.runtime.publish(ctx, runtime.TaskResumedEventTopic, &eventstypes.TaskResumed{ContainerID: t.id})
	return nil
}

func (t *task) setStatus(status runtime.Status) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.exit == nil {
		t.status = status
	}
}

// CloseIO has nothing to close: the container holds the stdin FIFO itself and
// reads EOF once dockerd closes its end.
func (t *task) CloseIO(context.Context) error { return nil }

func (t *task) ResizePty(context.Context, runtime.ConsoleSize) error {
	return t.unsupported("terminal")
}

func (t *task) Exec(context.Context, string, runtime.ExecOpts) (runtime.ExecProcess, error) {
	return nil, t.unsupported("exec")
}

func (t *task) Process(_ context.Context, id string) (runtime.ExecProcess, error) {
	return nil, fmt.Errorf("task %s: process %s: %w", t.id, id, errdefs.ErrNotFound)
}

func (t *task) Pids(context.Context) ([]runtime.ProcessInfo, error) {
	return nil, t.unsupported("listing processes")
}

func (t *task) Checkpoint(context.Context, string, *types.Any) error {
	return t.unsupported("checkpoint")
}

func (t *task) Update(context.Context, *types.Any, map[string]string) error {
	return t.unsupported("updating resources")
}

func (t *task) Stats(context.Context) (*types.Any, error) {
	return nil, t.unsupported("stats")
}

func (t *task) unsupported(operation string) error {
	return fmt.Errorf("task %s: %s: %w", t.id, operation, errdefs.ErrNotImplemented)
}
