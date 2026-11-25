package engine

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
	"sync"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/gateway"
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
// runc, each task here is a Rosetta container run by Host, and the runtime
// publishes the task events that a shim would.
type taskRuntime struct {
	host      Host
	publisher events.Publisher

	mu sync.Mutex
	// tasks is keyed by Rosetta container ID, which encodes the namespace.
	tasks map[string]*task
}

func registerTaskRuntime(host Host, supported []ocispec.Platform) *taskRuntime {
	rt := &taskRuntime{host: host, tasks: make(map[string]*task)}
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
	return rt
}

// containerID returns the Rosetta container ID of a task. Task IDs are unique
// only within a containerd namespace. runsc container IDs cannot contain ':'.
func containerID(namespace, taskID string) string {
	return namespace + ":" + taskID
}

// removeStale deletes the containers of a previous engine. The task runtime
// keeps its tasks in memory only, like containerd's shim manager would after
// losing its state directory, so they cannot be adopted; dockerd then records
// their containers as exited and applies their restart policies, as it does
// for containers whose task is gone after a daemon restart.
func (rt *taskRuntime) removeStale() error {
	list, err := rt.host.Containers()
	if err != nil {
		return fmt.Errorf("listing containers: %w", err)
	}
	for _, id := range strings.Split(list, "\n") {
		if !strings.Contains(id, ":") {
			continue
		}
		if err := rt.host.Delete(id); err != nil {
			return fmt.Errorf("removing stale container %s: %w", id, err)
		}
		log.L.WithField("container", id).Info("removed the container of a previous engine")
	}
	return nil
}

func (rt *taskRuntime) ID() string {
	return plugins.RuntimePluginV2.String() + ".task"
}

func (rt *taskRuntime) Create(ctx context.Context, taskID string, opts runtime.CreateOpts) (runtime.Task, error) {
	namespace, err := namespaces.NamespaceRequired(ctx)
	if err != nil {
		return nil, err
	}
	if opts.Checkpoint != "" {
		return nil, fmt.Errorf("task %s: restoring a checkpoint: %w", taskID, errdefs.ErrNotImplemented)
	}
	if opts.IO.Terminal {
		return nil, fmt.Errorf("task %s: terminal: %w", taskID, errdefs.ErrNotImplemented)
	}
	spec, err := sentrySpec(opts.Spec.GetValue())
	if err != nil {
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	encoded, err := json.Marshal(spec)
	if err != nil {
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	rootfs, err := encodeRootfs(opts.Rootfs)
	if err != nil {
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	t := &task{
		runtime:   rt,
		namespace: namespace,
		id:        taskID,
		container: containerID(namespace, taskID),
		io:        opts.IO,
		limits:    specLimits(spec),
		status:    runtime.CreatedStatus,
		exited:    make(chan struct{}),
		execs:     make(map[string]*execProcess),
	}
	rt.mu.Lock()
	if _, ok := rt.tasks[t.container]; ok {
		rt.mu.Unlock()
		return nil, fmt.Errorf("task %s: %w", taskID, errdefs.ErrAlreadyExists)
	}
	rt.tasks[t.container] = t
	rt.mu.Unlock()
	if err := t.create(encoded, rootfs); err != nil {
		rt.remove(t)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	rt.publish(ctx, runtime.TaskCreateEventTopic, &eventstypes.TaskCreate{
		ContainerID: taskID,
		IO:          &eventstypes.TaskIO{Stdin: opts.IO.Stdin, Stdout: opts.IO.Stdout, Stderr: opts.IO.Stderr},
	})
	return t, nil
}

// hostUDSAnnotation is the runsc flag --host-uds as an annotation.
const hostUDSAnnotation = "dev.gvisor.flag.host-uds"

// sentrySpec decodes the OCI spec of a task and sets the runsc flags that the
// engine chooses as annotations, the way containerd-shim-runsc-v1 takes runsc
// flags; an annotation in the spec takes precedence:
//   - the network, see sentryNetwork;
//   - host-uds=open: bind mounts may carry host Unix sockets, such as the
//     Docker API socket of a management UI, which a runc container connects
//     to. Sockets that the container binds stay inside its Sentry.
func sentrySpec(raw []byte) (*specs.Spec, error) {
	var spec specs.Spec
	if err := json.Unmarshal(raw, &spec); err != nil {
		return nil, fmt.Errorf("decoding the OCI spec: %w", err)
	}
	if spec.Annotations == nil {
		spec.Annotations = make(map[string]string)
	}
	if _, ok := spec.Annotations[gateway.NetworkAnnotation]; !ok {
		network, err := sentryNetwork(&spec)
		if err != nil {
			return nil, err
		}
		spec.Annotations[gateway.NetworkAnnotation] = network
	}
	if _, ok := spec.Annotations[hostUDSAnnotation]; !ok {
		spec.Annotations[hostUDSAnnotation] = "open"
	}
	return &spec, nil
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
	if err := rt.host.Delete(t.container); err != nil {
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	rt.remove(t)
	exit := t.exitOrNow()
	rt.publish(ctx, runtime.TaskDeleteEventTopic, &eventstypes.TaskDelete{
		ContainerID: taskID,
		Pid:         exit.Pid,
		ExitStatus:  exit.Status,
		ExitedAt:    protobuf.ToTimestamp(exit.Timestamp),
	})
	return exit, nil
}

// containerByPID returns the Rosetta container of the task whose Sentry has pid.
func (rt *taskRuntime) containerByPID(pid uint32) (string, bool) {
	rt.mu.Lock()
	defer rt.mu.Unlock()
	for id, t := range rt.tasks {
		t.mu.Lock()
		match := t.pid == pid
		t.mu.Unlock()
		if match {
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
	exit, ok := t.setExited(status, time.Now())
	if !ok {
		return
	}
	t.killExecs(exit.Timestamp)
	ctx := namespaces.WithNamespace(context.Background(), t.namespace)
	rt.publish(ctx, runtime.TaskExitEventTopic, &eventstypes.TaskExit{
		ContainerID: t.id,
		ID:          t.id,
		Pid:         exit.Pid,
		ExitStatus:  exit.Status,
		ExitedAt:    protobuf.ToTimestamp(exit.Timestamp),
	})
}

func (rt *taskRuntime) publish(ctx context.Context, topic string, event events.Event) {
	if err := rt.publisher.Publish(ctx, topic, event); err != nil {
		log.G(ctx).WithError(err).WithField("topic", topic).Error("publishing a task event")
	}
}
