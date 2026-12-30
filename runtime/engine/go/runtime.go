package engine

import (
	"context"
	"encoding/json"
	"fmt"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	eventstypes "github.com/containerd/containerd/api/events"
	"github.com/containerd/containerd/v2/core/events"
	"github.com/containerd/containerd/v2/core/runtime"
	"github.com/containerd/containerd/v2/pkg/namespaces"
	"github.com/containerd/containerd/v2/pkg/protobuf"
	"github.com/containerd/containerd/v2/plugins"
	"github.com/containerd/errdefs"
	"github.com/containerd/log"
	"github.com/containerd/plugin"
	"github.com/containerd/plugin/registry"
	ocispec "github.com/opencontainers/image-spec/specs-go/v1"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

// taskRuntime is containerd's task runtime, the RuntimePluginV2 "task" that
// the tasks service drives. Where containerd starts a shim process that runs
// runc, each task here is an ASL container run by Host, and the runtime
// publishes the task events that a shim would.
type taskRuntime struct {
	host      Host
	dataDir   string
	publisher events.Publisher

	mu sync.Mutex
	// tasks is keyed by ASL container ID, which encodes the namespace.
	tasks map[string]*task
}

func newTaskRuntime(host Host, dataDir string) *taskRuntime {
	return &taskRuntime{host: host, dataDir: dataDir, tasks: make(map[string]*task)}
}

func (rt *taskRuntime) register(supported []ocispec.Platform) {
	registry.Register(&plugin.Registration{
		Type:     plugins.RuntimePluginV2,
		ID:       "task",
		Requires: []plugin.Type{plugins.EventPlugin},
		InitFn: func(ic *plugin.InitContext) (any, error) {
			ic.Meta.Platforms = append(ic.Meta.Platforms, supported...)
			ep, err := ic.GetSingle(plugins.EventPlugin)
			if err != nil {
				return nil, err
			}
			rt.publisher = ep.(events.Publisher)
			return rt, nil
		},
	})
}

// containerID returns the ASL container ID of a task. Task IDs are unique
// only within a containerd namespace.
func containerID(namespace, taskID string) string {
	return namespace + ":" + taskID
}

func (*taskRuntime) ID() string {
	return plugins.RuntimePluginV2.String() + ".task"
}

func (rt *taskRuntime) Create(ctx context.Context, taskID string, opts runtime.CreateOpts) (runtime.Task, error) {
	namespace, err := namespaces.NamespaceRequired(ctx)
	if err != nil {
		return nil, err
	}
	container := containerID(namespace, taskID)
	spec, shared, err := sentrySpec(opts.Spec.GetValue(), rt.dataDir, container)
	if err != nil {
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	encoded, err := json.Marshal(spec)
	if err != nil {
		cleanupContainerSocketDirs(rt.dataDir, container, true)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	rootfs, err := encodeRootfs(opts.Rootfs)
	if err != nil {
		cleanupContainerSocketDirs(rt.dataDir, container, true)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	var consoleSize *specs.Box
	if spec.Process != nil {
		consoleSize = spec.Process.ConsoleSize
	}
	t := &task{
		runtime:          rt,
		namespace:        namespace,
		id:               taskID,
		container:        container,
		io:               opts.IO,
		checkpoint:       opts.Checkpoint,
		removeCheckpoint: opts.Checkpoint != "" && !opts.RestoreFromPath,
		limits:           specLimits(spec),
		audioEnabled:     spec.Annotations[mountspec.AudioAnnotation] == "true",
		graphicsEnabled:  spec.Annotations[mountspec.GraphicsAnnotation] == "true",
		status:           runtime.CreatedStatus,
		creating:         true,
		exited:           make(chan struct{}),
		execs:            make(map[string]*execProcess),
	}
	rt.mu.Lock()
	if _, ok := rt.tasks[t.container]; ok {
		rt.mu.Unlock()
		return nil, fmt.Errorf("task %s: %w", taskID, errdefs.ErrAlreadyExists)
	}
	sandboxID, pidTargetID, ipcTargetID, err := rt.resolveSandboxLocked(shared)
	if err != nil {
		rt.mu.Unlock()
		cleanupContainerSocketDirs(rt.dataDir, t.container, true)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	if sandboxID != "" && opts.Checkpoint != "" {
		rt.mu.Unlock()
		cleanupContainerSocketDirs(rt.dataDir, t.container, true)
		return nil, fmt.Errorf("task %s: checkpoint restore into a shared-network sandbox: %w", taskID, errdefs.ErrNotImplemented)
	}
	t.sandbox, t.pidTarget, t.ipcTarget = sandboxID, pidTargetID, ipcTargetID
	rt.tasks[t.container] = t
	rt.mu.Unlock()
	if err := t.create(ctx, encoded, rootfs, consoleSize); err != nil {
		rt.remove(t)
		t.cleanupCheckpoint()
		cleanupContainerSocketDirs(rt.dataDir, t.container, true)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	t.finishCreate(ctx)
	return t, nil
}

// resolveSandboxLocked validates namespace joins under ASL's single-netns
// Sentry model (matching runsc's pod sandbox): sharing PID or IPC namespaces
// requires also sharing the same target container's network namespace.
func (rt *taskRuntime) resolveSandboxLocked(shared sharedNamespaces) (sandboxID, pidTargetID, ipcTargetID string, err error) {
	if shared.netPID == 0 {
		if shared.pidPID != 0 {
			return "", "", "", fmt.Errorf("sharing PID namespace of PID %d requires sharing its network namespace (--network container:<id>): %w", shared.pidPID, errdefs.ErrNotImplemented)
		}
		if shared.ipcPID != 0 {
			return "", "", "", fmt.Errorf("sharing IPC namespace of PID %d requires sharing its network namespace (--network container:<id>): %w", shared.ipcPID, errdefs.ErrNotImplemented)
		}
		return "", "", "", nil
	}
	sandboxID, ok := rt.containerByPIDLocked(shared.netPID)
	if !ok {
		return "", "", "", fmt.Errorf("joining network namespace of PID %d: target container not found: %w", shared.netPID, errdefs.ErrNotFound)
	}
	if shared.pidPID != 0 {
		if shared.pidPID != shared.netPID {
			return "", "", "", fmt.Errorf("sharing PID namespace of PID %d with network namespace of different container PID %d: %w", shared.pidPID, shared.netPID, errdefs.ErrNotImplemented)
		}
		pidTargetID = sandboxID
	}
	if shared.ipcPID != 0 {
		if shared.ipcPID != shared.netPID {
			return "", "", "", fmt.Errorf("sharing IPC namespace of PID %d with network namespace of different container PID %d: %w", shared.ipcPID, shared.netPID, errdefs.ErrNotImplemented)
		}
		ipcTargetID = sandboxID
	}
	return sandboxID, pidTargetID, ipcTargetID, nil
}

func (rt *taskRuntime) Get(ctx context.Context, taskID string) (runtime.Task, error) {
	namespace, err := namespaces.NamespaceRequired(ctx)
	if err != nil {
		return nil, err
	}
	rt.mu.Lock()
	defer rt.mu.Unlock()
	t, ok := rt.tasks[containerID(namespace, taskID)]
	if !ok {
		return nil, fmt.Errorf("task %s: %w", taskID, errdefs.ErrNotFound)
	}
	return t, nil
}

func (rt *taskRuntime) Tasks(ctx context.Context, all bool) ([]runtime.Task, error) {
	namespace, _ := namespaces.Namespace(ctx)
	rt.mu.Lock()
	defer rt.mu.Unlock()
	var result []runtime.Task
	for _, t := range rt.tasks {
		if all || t.namespace == namespace {
			result = append(result, t)
		}
	}
	return result, nil
}

func (rt *taskRuntime) Delete(ctx context.Context, taskID string) (*runtime.Exit, error) {
	value, err := rt.Get(ctx, taskID)
	if err != nil {
		return nil, err
	}
	t := value.(*task)
	if !t.beginDelete() {
		return nil, fmt.Errorf("task %s: %w", taskID, errdefs.ErrNotFound)
	}
	if err := rt.host.Delete(ctx, t.container); err != nil {
		t.abortDelete()
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	rt.remove(t)
	exit := t.exitOrNow()
	t.cleanupExecs(exit.Timestamp)
	t.closePTY()
	t.cleanupCheckpoint()
	cleanupContainerSocketDirs(rt.dataDir, t.container, false)
	t.eventMu.Lock()
	t.mu.Lock()
	t.deleted = true
	t.pendingExit = false
	t.mu.Unlock()
	rt.publish(ctx, runtime.TaskDeleteEventTopic, &eventstypes.TaskDelete{
		ContainerID: taskID,
		Pid:         exit.Pid,
		ExitStatus:  exit.Status,
		ExitedAt:    protobuf.ToTimestamp(exit.Timestamp),
	})
	t.eventMu.Unlock()
	return exit, nil
}

// containerByPID returns an ASL container whose Sentry has pid, preferring
// the sandbox's root container when still present.
func (rt *taskRuntime) containerByPID(pid uint32) (string, bool) {
	rt.mu.Lock()
	defer rt.mu.Unlock()
	return rt.containerByPIDLocked(pid)
}

func (rt *taskRuntime) containerByPIDLocked(pid uint32) (string, bool) {
	var fallback string
	for id, t := range rt.tasks {
		t.mu.Lock()
		match := t.pid == pid
		t.mu.Unlock()
		if !match {
			continue
		}
		if t.sandbox == "" {
			return id, true
		}
		if fallback == "" {
			fallback = id
		}
	}
	return fallback, fallback != ""
}

// containerByTaskID returns the ASL container ID of the active task with taskID.
func (rt *taskRuntime) containerByTaskID(taskID string) (string, bool) {
	rt.mu.Lock()
	defer rt.mu.Unlock()
	for id, t := range rt.tasks {
		if t.id == taskID {
			return id, true
		}
	}
	return "", false
}

func (rt *taskRuntime) remove(t *task) {
	rt.mu.Lock()
	defer rt.mu.Unlock()
	if rt.tasks[t.container] == t {
		delete(rt.tasks, t.container)
	}
}

// exited records the exit of a container's init process.
func (rt *taskRuntime) exited(container string, status uint32) {
	rt.mu.Lock()
	t, ok := rt.tasks[container]
	rt.mu.Unlock()
	if !ok {
		log.L.WithField("container", container).Warn("exit of a container without a task")
		return
	}
	exit, publishNow := t.recordExit(status, time.Now())
	if !publishNow {
		return
	}
	t.killExecs(exit.Timestamp)
	t.eventMu.Lock()
	t.publishExitLocked(exit)
	t.eventMu.Unlock()
}

func (rt *taskRuntime) publish(ctx context.Context, topic string, event events.Event) {
	if err := rt.publisher.Publish(ctx, topic, event); err != nil {
		log.G(ctx).WithError(err).WithField("topic", topic).Error("publishing a task event")
	}
}
