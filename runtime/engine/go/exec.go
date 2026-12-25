package engine

import (
	"context"
	"encoding/json"
	"fmt"
	"sync"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	eventstypes "github.com/containerd/containerd/api/events"
	"github.com/containerd/containerd/v2/core/runtime"
	"github.com/containerd/containerd/v2/pkg/namespaces"
	"github.com/containerd/containerd/v2/pkg/protobuf"
	"github.com/containerd/errdefs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

// execProcess is a process that docker exec adds to a task. As a shim does,
// it opens the stdio FIFOs when the process is added and starts the process
// in the container at Start.
type execProcess struct {
	task    *task
	id      string
	process []byte // OCI runtime-spec Process in JSON
	io      runtime.IO

	eventMu sync.Mutex // serializes published exec events; always acquired before mu

	mu            sync.Mutex
	stdio         []int
	pty           *terminalIO
	session       ExecSession
	status        runtime.Status
	adding        bool
	starting      bool
	pendingExit   bool
	exitPublished bool
	exit          *runtime.Exit
	exited        chan struct{}
}

var _ runtime.ExecProcess = (*execProcess)(nil)

func (t *task) prepareExecProcess(raw []byte) ([]byte, *specs.Box, error) {
	var proc specs.Process
	if err := json.Unmarshal(raw, &proc); err != nil {
		return nil, nil, err
	}
	if !t.audioEnabled && !t.graphicsEnabled {
		return raw, proc.ConsoleSize, nil
	}
	if t.audioEnabled {
		applyAudioEnv(&proc)
	}
	if t.graphicsEnabled {
		applyGraphicsEnv(&proc)
	}
	encoded, err := json.Marshal(&proc)
	if err != nil {
		return nil, nil, err
	}
	return encoded, proc.ConsoleSize, nil
}

func (t *task) Exec(ctx context.Context, id string, opts runtime.ExecOpts) (runtime.ExecProcess, error) {
	var (
		stdio       []int
		pty         *terminalIO
		err         error
		processSpec = opts.Spec.GetValue()
		consoleSize *specs.Box
	)
	if opts.IO.Terminal || t.audioEnabled || t.graphicsEnabled {
		processSpec, consoleSize, err = t.prepareExecProcess(processSpec)
		if err != nil {
			return nil, fmt.Errorf("task %s: exec %s: decoding process: %w", t.id, id, err)
		}
	}
	if opts.IO.Terminal {
		pty, stdio, err = openTerminal(opts.IO, consoleSize)
	} else {
		stdio, err = openStdio(opts.IO)
	}
	if err != nil {
		return nil, fmt.Errorf("task %s: exec %s: %w", t.id, id, err)
	}
	p := &execProcess{
		task:    t,
		id:      id,
		process: processSpec,
		io:      opts.IO,
		stdio:   stdio,
		pty:     pty,
		status:  runtime.CreatedStatus,
		adding:  true,
		exited:  make(chan struct{}),
	}
	t.mu.Lock()
	if t.status != runtime.RunningStatus {
		t.mu.Unlock()
		closeAll(stdio)
		if pty != nil {
			pty.close()
		}
		return nil, fmt.Errorf("task %s is not running: %w", t.id, errdefs.ErrFailedPrecondition)
	}
	if _, ok := t.execs[id]; ok {
		t.mu.Unlock()
		closeAll(stdio)
		if pty != nil {
			pty.close()
		}
		return nil, fmt.Errorf("task %s: exec %s: %w", t.id, id, errdefs.ErrAlreadyExists)
	}
	t.execs[id] = p
	t.mu.Unlock()
	p.eventMu.Lock()
	t.runtime.publish(ctx, runtime.TaskExecAddedEventTopic, &eventstypes.TaskExecAdded{ContainerID: t.id, ExecID: id})
	p.mu.Lock()
	p.adding = false
	pending := p.takePendingExitLocked()
	p.mu.Unlock()
	if pending != nil {
		p.publishExitLocked(pending)
	}
	p.eventMu.Unlock()
	return p, nil
}

func (t *task) Process(_ context.Context, id string) (runtime.ExecProcess, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	p, ok := t.execs[id]
	if !ok {
		return nil, fmt.Errorf("task %s: process %s: %w", t.id, id, errdefs.ErrNotFound)
	}
	return p, nil
}

// killExecs records the exit of the exec processes that are still running
// when the container's init exits: the container's kernel ends them with
// SIGKILL, and a Sentry that died reports nothing for them.
func (t *task) killExecs(at time.Time) {
	t.mu.Lock()
	execs := make([]*execProcess, 0, len(t.execs))
	for _, p := range t.execs {
		execs = append(execs, p)
	}
	t.mu.Unlock()
	for _, p := range execs {
		p.exitedWith(128+9, at)
	}
}

// cleanupExecs terminates and releases all remaining exec processes when a task
// is deleted, closing any stdio FDs and PTY bridges that were never reaped.
func (t *task) cleanupExecs(at time.Time) {
	t.mu.Lock()
	execs := make([]*execProcess, 0, len(t.execs))
	for id, p := range t.execs {
		execs = append(execs, p)
		delete(t.execs, id)
	}
	t.mu.Unlock()
	for _, p := range execs {
		p.exitedWith(128+9, at)
		p.closePTY()
	}
}

func (p *execProcess) ID() string { return p.id }

func (p *execProcess) State(context.Context) (runtime.State, error) {
	pid := p.task.pidOf()
	p.mu.Lock()
	defer p.mu.Unlock()
	state := runtime.State{
		Status:   p.status,
		Pid:      pid,
		Stdin:    p.io.Stdin,
		Stdout:   p.io.Stdout,
		Stderr:   p.io.Stderr,
		Terminal: p.io.Terminal,
	}
	if p.exit != nil {
		state.ExitStatus = p.exit.Status
		state.ExitedAt = p.exit.Timestamp
	}
	return state, nil
}

func (p *execProcess) Start(ctx context.Context) error {
	p.mu.Lock()
	if p.starting || p.status != runtime.CreatedStatus || len(p.stdio) != 3 {
		p.mu.Unlock()
		return fmt.Errorf("task %s: exec %s is not created: %w", p.task.id, p.id, errdefs.ErrFailedPrecondition)
	}
	p.starting = true
	stdio, pty := p.stdio, p.pty
	p.stdio = nil
	p.status = runtime.RunningStatus
	p.mu.Unlock()
	request, err := proto.Marshal(&hostedpb.ExecRequest{
		Process: &hostedpb.ExecRequest_ProcessJson{ProcessJson: string(p.process)},
	})
	if err != nil {
		closeAll(stdio)
		p.failStart(pty)
		return fmt.Errorf("task %s: encoding exec %s request: %w", p.task.id, p.id, err)
	}
	var session ExecSession
	if err = ctx.Err(); err != nil {
		closeAll(stdio)
	} else {
		session, err = p.task.runtime.host.Exec(
			ctx,
			p.task.container,
			request,
			int64(stdio[0]),
			int64(stdio[1]),
			int64(stdio[2]),
			execListener{p},
		)
	}
	if err != nil {
		p.failStart(pty)
		return fmt.Errorf("task %s: exec %s: %w", p.task.id, p.id, err)
	}
	p.mu.Lock()
	p.session = session
	exited := p.exit != nil
	p.mu.Unlock()
	if pty != nil {
		if exited {
			pty.close()
		} else {
			pty.start(session.SignalForeground)
		}
	}
	p.eventMu.Lock()
	p.task.runtime.publish(ctx, runtime.TaskExecStartedEventTopic, &eventstypes.TaskExecStarted{
		ContainerID: p.task.id, ExecID: p.id, Pid: p.task.pidOf(),
	})
	p.mu.Lock()
	p.starting = false
	pending := p.takePendingExitLocked()
	p.mu.Unlock()
	if pending != nil {
		p.publishExitLocked(pending)
	}
	p.eventMu.Unlock()
	return nil
}

func (p *execProcess) failStart(pty *terminalIO) {
	if pty != nil {
		pty.close()
	}
	p.mu.Lock()
	p.starting = false
	pending := p.takePendingExitLocked()
	p.mu.Unlock()
	if pending != nil {
		p.eventMu.Lock()
		p.publishExitLocked(pending)
		p.eventMu.Unlock()
		return
	}
	p.exitedWith(255, time.Now())
}

// execListener carries the exit of an exec process from its container.
type execListener struct{ p *execProcess }

func (l execListener) OnExit(code int32) { l.p.exitedWith(uint32(code), time.Now()) }

// exitedWith records the exit once and publishes it after ExecAdded/ExecStarted.
func (p *execProcess) exitedWith(status uint32, at time.Time) {
	pid := p.task.pidOf()
	p.mu.Lock()
	if p.exit != nil {
		p.mu.Unlock()
		return
	}
	p.exit = &runtime.Exit{Pid: pid, Status: status, Timestamp: at}
	p.status = runtime.StoppedStatus
	closeAll(p.stdio)
	p.stdio = nil
	close(p.exited)
	if p.adding || p.starting {
		p.pendingExit = true
		p.mu.Unlock()
		return
	}
	exit := p.exit
	p.mu.Unlock()
	p.eventMu.Lock()
	p.publishExitLocked(exit)
	p.eventMu.Unlock()
}

func (p *execProcess) takePendingExitLocked() *runtime.Exit {
	if !p.pendingExit {
		return nil
	}
	p.pendingExit = false
	return p.exit
}

func (p *execProcess) publishExitLocked(exit *runtime.Exit) {
	p.mu.Lock()
	if p.exitPublished {
		p.mu.Unlock()
		return
	}
	p.exitPublished = true
	p.mu.Unlock()
	ctx := namespaces.WithNamespace(context.Background(), p.task.namespace)
	p.task.runtime.publish(ctx, runtime.TaskExitEventTopic, &eventstypes.TaskExit{
		ContainerID: p.task.id,
		ID:          p.id,
		Pid:         exit.Pid,
		ExitStatus:  exit.Status,
		ExitedAt:    protobuf.ToTimestamp(exit.Timestamp),
	})
}

func (p *execProcess) closePTY() {
	p.mu.Lock()
	pty := p.pty
	p.mu.Unlock()
	if pty != nil {
		pty.waitAndClose()
	}
}

func (p *execProcess) Kill(_ context.Context, signal uint32, _ bool) error {
	p.mu.Lock()
	session, finished := p.session, p.exit != nil
	p.mu.Unlock()
	if finished || session == nil {
		return fmt.Errorf("task %s: exec %s is not running: %w", p.task.id, p.id, errdefs.ErrNotFound)
	}
	return session.Signal(int32(signal))
}

func (p *execProcess) Wait(ctx context.Context) (*runtime.Exit, error) {
	select {
	case <-p.exited:
		p.mu.Lock()
		defer p.mu.Unlock()
		return p.exit, nil
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

// Delete removes the process from its task. A process that has not exited
// keeps running, as with runc, whose shim refuses to delete it.
func (p *execProcess) Delete(context.Context) (*runtime.Exit, error) {
	p.mu.Lock()
	exit, status, pty := p.exit, p.status, p.pty
	p.mu.Unlock()
	if status == runtime.RunningStatus {
		return nil, fmt.Errorf("task %s: exec %s is running: %w", p.task.id, p.id, errdefs.ErrFailedPrecondition)
	}
	p.task.mu.Lock()
	delete(p.task.execs, p.id)
	p.task.mu.Unlock()
	if exit == nil {
		// Never started.
		p.mu.Lock()
		closeAll(p.stdio)
		p.stdio = nil
		p.mu.Unlock()
		exit = &runtime.Exit{Pid: p.task.pidOf(), Timestamp: time.Now()}
	}
	if pty != nil {
		pty.waitAndClose()
	}
	return exit, nil
}

// CloseIO closes the stdin side of a terminal exec process, as for the task.
func (p *execProcess) CloseIO(context.Context) error {
	p.mu.Lock()
	pty := p.pty
	p.mu.Unlock()
	if pty != nil {
		pty.closeStdin()
	}
	return nil
}

func (p *execProcess) ResizePty(_ context.Context, size runtime.ConsoleSize) error {
	p.mu.Lock()
	pty, session, finished := p.pty, p.session, p.exit != nil
	p.mu.Unlock()
	if pty == nil {
		return fmt.Errorf("task %s: exec %s has no terminal: %w", p.task.id, p.id, errdefs.ErrFailedPrecondition)
	}
	if err := pty.resize(size); err != nil {
		return fmt.Errorf("task %s: exec %s: resizing pty: %w", p.task.id, p.id, err)
	}
	if !finished && session != nil {
		// The process may have exited concurrently; the winsize is already set.
		_ = session.SignalForeground(int32(unix.SIGWINCH))
	}
	return nil
}
