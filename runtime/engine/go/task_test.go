package engine

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"os"
	"path/filepath"
	"slices"
	"sync"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/containerd/containerd/v2/core/events"
	"github.com/containerd/containerd/v2/core/runtime"
	"github.com/containerd/containerd/v2/pkg/namespaces"
	"github.com/containerd/containerd/v2/pkg/protobuf/types"
	"github.com/containerd/typeurl/v2"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

type cgroupWrite struct {
	controller, group, name, value string
}

type stubTaskHost struct {
	Host
	writes   []cgroupWrite
	onCreate func(containerID string) (int64, error)
	onStart  func(containerID string) (int64, error)
	onPause  func(containerID string) error
	onResume func(containerID string) error
	onExec   func(containerID string, listener ExecSessionListener) (ExecSession, error)
	onDelete func(containerID string) error
}

func (h *stubTaskHost) WriteCgroupControl(_ context.Context, _, controller, groupPath, name, value string) error {
	h.writes = append(h.writes, cgroupWrite{controller, groupPath, name, value})
	return nil
}

func (h *stubTaskHost) Create(_ context.Context, containerID, _, _, _, _ string, _ []byte) (int64, error) {
	if h.onCreate != nil {
		return h.onCreate(containerID)
	}
	return 100, nil
}

func (h *stubTaskHost) Start(_ context.Context, containerID string, stdin, stdout, stderr int64) (int64, error) {
	closeAll([]int{int(stdin), int(stdout), int(stderr)})
	if h.onStart != nil {
		return h.onStart(containerID)
	}
	return 100, nil
}

func (h *stubTaskHost) Exec(_ context.Context, containerID string, _ []byte, stdin, stdout, stderr int64, listener ExecSessionListener) (ExecSession, error) {
	closeAll([]int{int(stdin), int(stdout), int(stderr)})
	if h.onExec != nil {
		return h.onExec(containerID, listener)
	}
	return stubExecSession{}, nil
}

func (h *stubTaskHost) Pause(_ context.Context, containerID string) error {
	if h.onPause != nil {
		return h.onPause(containerID)
	}
	return nil
}

func (h *stubTaskHost) Resume(_ context.Context, containerID string) error {
	if h.onResume != nil {
		return h.onResume(containerID)
	}
	return nil
}

func (h *stubTaskHost) Delete(_ context.Context, containerID string) error {
	if h.onDelete != nil {
		return h.onDelete(containerID)
	}
	return nil
}

type stubExecSession struct{}

func (stubExecSession) Signal(int32) error           { return nil }
func (stubExecSession) SignalForeground(int32) error { return nil }

type recordingPublisher struct {
	mu        sync.Mutex
	topics    []string
	onPublish func(topic string)
}

func (p *recordingPublisher) Publish(_ context.Context, topic string, _ events.Event) error {
	if p.onPublish != nil {
		p.onPublish(topic)
	}
	p.mu.Lock()
	p.topics = append(p.topics, topic)
	p.mu.Unlock()
	return nil
}

func (p *recordingPublisher) snapshot() []string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return slices.Clone(p.topics)
}

func testCreateOpts(t *testing.T) runtime.CreateOpts {
	t.Helper()
	raw, err := json.Marshal(&specs.Spec{
		Version: specs.Version,
		Process: &specs.Process{Args: []string{"/bin/true"}},
		Root:    &specs.Root{Path: "rootfs"},
	})
	if err != nil {
		t.Fatalf("Marshal spec: %v", err)
	}
	return runtime.CreateOpts{
		Spec: &types.Any{TypeUrl: "application/vnd.oci.runtime.spec.v1+json", Value: raw},
	}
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
	wantClear := []cgroupWrite{{"pids", "/moby:c1", "pids.max", "max"}}
	if !slices.Equal(host.writes, wantClear) {
		t.Fatalf("clear writes = %v, want %v", host.writes, wantClear)
	}
	if tk.limits.pids != math.MaxUint64 {
		t.Fatalf("cleared pids limit = %d, want MaxUint64", tk.limits.pids)
	}
}

func TestTaskAndExecEventOrderingOnImmediateExit(t *testing.T) {
	ctx := namespaces.WithNamespace(context.Background(), "moby")
	pub := &recordingPublisher{}
	var rt *taskRuntime
	host := &stubTaskHost{
		onStart: func(cid string) (int64, error) {
			// Init exits synchronously before Start returns and publishes TaskStart.
			rt.exited(cid, 0)
			return 42, nil
		},
	}
	rt = &taskRuntime{host: host, publisher: pub, tasks: make(map[string]*task)}

	tk, err := rt.Create(ctx, "fast-init", testCreateOpts(t))
	if err != nil {
		t.Fatalf("Create: %v", err)
	}
	if err := tk.Start(ctx); err != nil {
		t.Fatalf("Start: %v", err)
	}
	if _, err := rt.Delete(ctx, "fast-init"); err != nil {
		t.Fatalf("Delete: %v", err)
	}
	want := []string{
		runtime.TaskCreateEventTopic,
		runtime.TaskStartEventTopic,
		runtime.TaskExitEventTopic,
		runtime.TaskDeleteEventTopic,
	}
	if got := pub.snapshot(); !slices.Equal(got, want) {
		t.Fatalf("fast-init event topics = %v, want %v", got, want)
	}

	// Exec exiting before Host.Exec returns must still publish ExecAdded -> ExecStarted -> TaskExit.
	pub2 := &recordingPublisher{}
	host2 := &stubTaskHost{
		onExec: func(_ string, listener ExecSessionListener) (ExecSession, error) {
			listener.OnExit(7)
			return stubExecSession{}, nil
		},
	}
	rt2 := &taskRuntime{host: host2, publisher: pub2, tasks: make(map[string]*task)}
	tk2, err := rt2.Create(ctx, "fast-exec", testCreateOpts(t))
	if err != nil {
		t.Fatalf("Create 2: %v", err)
	}
	if err := tk2.Start(ctx); err != nil {
		t.Fatalf("Start 2: %v", err)
	}
	procRaw, err := json.Marshal(&specs.Process{Args: []string{"/bin/true"}})
	if err != nil {
		t.Fatalf("Marshal process: %v", err)
	}
	execProc, err := tk2.Exec(ctx, "e1", runtime.ExecOpts{
		Spec: &types.Any{TypeUrl: "application/vnd.oci.runtime.spec.process.v1+json", Value: procRaw},
	})
	if err != nil {
		t.Fatalf("Exec: %v", err)
	}
	if err := execProc.Start(ctx); err != nil {
		t.Fatalf("exec Start: %v", err)
	}
	exit, err := execProc.Wait(ctx)
	if err != nil || exit.Status != 7 {
		t.Fatalf("exec Wait = (%+v, %v), want status 7", exit, err)
	}
	// Late init exit after Delete must not publish TaskExit after TaskDelete.
	if _, err := rt2.Delete(ctx, "fast-exec"); err != nil {
		t.Fatalf("Delete 2: %v", err)
	}
	rt2.exited(containerID("moby", "fast-exec"), 0)

	want2 := []string{
		runtime.TaskCreateEventTopic,
		runtime.TaskStartEventTopic,
		runtime.TaskExecAddedEventTopic,
		runtime.TaskExecStartedEventTopic,
		runtime.TaskExitEventTopic,
		runtime.TaskDeleteEventTopic,
	}
	if got := pub2.snapshot(); !slices.Equal(got, want2) {
		t.Fatalf("fast-exec event topics = %v, want %v", got, want2)
	}
}

func TestTaskExitDuringCreateFlushesAfterTaskCreate(t *testing.T) {
	ctx := namespaces.WithNamespace(context.Background(), "moby")
	pub := &recordingPublisher{}
	var rt *taskRuntime
	host := &stubTaskHost{
		onCreate: func(cid string) (int64, error) {
			// Crash callback fires during Host.Create before TaskCreate is published.
			rt.exited(cid, 137)
			return 55, nil
		},
	}
	rt = &taskRuntime{host: host, publisher: pub, tasks: make(map[string]*task)}
	if _, err := rt.Create(ctx, "crash-create", testCreateOpts(t)); err != nil {
		t.Fatalf("Create: %v", err)
	}
	want := []string{
		runtime.TaskCreateEventTopic,
		runtime.TaskExitEventTopic,
	}
	if got := pub.snapshot(); !slices.Equal(got, want) {
		t.Fatalf("crash-create event topics = %v, want %v", got, want)
	}
}

func TestTaskPauseResumeHoldEventMuAndSkipAfterDelete(t *testing.T) {
	ctx := namespaces.WithNamespace(context.Background(), "moby")
	var (
		rt *taskRuntime
		tk *task
	)
	pub := &recordingPublisher{
		onPublish: func(topic string) {
			if topic == runtime.TaskPausedEventTopic || topic == runtime.TaskResumedEventTopic {
				if tk.eventMu.TryLock() {
					tk.eventMu.Unlock()
					t.Errorf("%s published without holding eventMu", topic)
				}
			}
		},
	}
	host := &stubTaskHost{}
	rt = newTaskRuntime(host, "")
	rt.publisher = pub

	created, err := rt.Create(ctx, "pause-resume", testCreateOpts(t))
	if err != nil {
		t.Fatalf("Create: %v", err)
	}
	tk = created.(*task)
	if err := tk.Start(ctx); err != nil {
		t.Fatalf("Start: %v", err)
	}
	if err := tk.Pause(ctx); err != nil {
		t.Fatalf("Pause: %v", err)
	}
	if st, err := tk.State(ctx); err != nil || st.Status != runtime.PausedStatus {
		t.Fatalf("State after Pause = (%+v, %v), want PausedStatus", st, err)
	}
	if err := tk.Resume(ctx); err != nil {
		t.Fatalf("Resume: %v", err)
	}
	if st, err := tk.State(ctx); err != nil || st.Status != runtime.RunningStatus {
		t.Fatalf("State after Resume = (%+v, %v), want RunningStatus", st, err)
	}

	// Delete completing before Pause takes eventMu must suppress TaskPaused.
	host.onPause = func(string) error {
		_, delErr := rt.Delete(ctx, "pause-resume")
		return delErr
	}
	if err := tk.Pause(ctx); err != nil {
		t.Fatalf("Pause racing Delete: %v", err)
	}
	if st, err := tk.State(ctx); err != nil || st.Status != runtime.StoppedStatus {
		t.Fatalf("State after Delete = (%+v, %v), want StoppedStatus", st, err)
	}
	want := []string{
		runtime.TaskCreateEventTopic,
		runtime.TaskStartEventTopic,
		runtime.TaskPausedEventTopic,
		runtime.TaskResumedEventTopic,
		runtime.TaskDeleteEventTopic,
	}
	if got := pub.snapshot(); !slices.Equal(got, want) {
		t.Fatalf("event topics = %v, want %v", got, want)
	}
}

func TestCreateFailureCleansUpAllSocketAndModelDirs(t *testing.T) {
	ctx := namespaces.WithNamespace(context.Background(), "moby")
	dataDir := t.TempDir()
	host := &stubTaskHost{
		onCreate: func(string) (int64, error) {
			return 0, errors.New("boom")
		},
	}
	rt := newTaskRuntime(host, dataDir)
	rt.publisher = &recordingPublisher{}

	raw, err := json.Marshal(&specs.Spec{
		Version: specs.Version,
		Process: &specs.Process{Args: []string{"/bin/true"}},
		Root:    &specs.Root{Path: "rootfs"},
		Annotations: map[string]string{
			mountspec.GraphicsAnnotation:  "true",
			mountspec.TpmAnnotation:       "true",
			mountspec.InferenceAnnotation: "true",
		},
	})
	if err != nil {
		t.Fatalf("Marshal spec: %v", err)
	}
	opts := runtime.CreateOpts{
		Spec: &types.Any{TypeUrl: "application/vnd.oci.runtime.spec.v1+json", Value: raw},
	}
	if _, err := rt.Create(ctx, "fail-dirs", opts); err == nil {
		t.Fatal("expected Create error")
	}

	cid := containerID("moby", "fail-dirs")
	key := mountspec.ContainerKey(cid)
	for _, dir := range []string{
		mountspec.ContainerSocketDir(dataDir, "graphics", cid),
		mountspec.ContainerSocketDir(dataDir, "tpm", cid),
		mountspec.ContainerSocketDir(dataDir, "inference", cid),
		filepath.Join(dataDir, "run", "inference", "models", key),
	} {
		if _, err := os.Stat(dir); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("expected %s removed on Create failure, stat err = %v", dir, err)
		}
	}

	// Successful Create + Delete removes socket dirs while keeping models/<hex16> at 0o777.
	host.onCreate = nil
	if _, err := rt.Create(ctx, "ok-dirs", opts); err != nil {
		t.Fatalf("Create ok-dirs: %v", err)
	}
	if _, err := rt.Delete(ctx, "ok-dirs"); err != nil {
		t.Fatalf("Delete ok-dirs: %v", err)
	}
	okCid := containerID("moby", "ok-dirs")
	okKey := mountspec.ContainerKey(okCid)
	for _, dir := range []string{
		mountspec.ContainerSocketDir(dataDir, "graphics", okCid),
		mountspec.ContainerSocketDir(dataDir, "tpm", okCid),
		mountspec.ContainerSocketDir(dataDir, "inference", okCid),
	} {
		if _, err := os.Stat(dir); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("expected %s removed on Delete, stat err = %v", dir, err)
		}
	}
	modelsDir := filepath.Join(dataDir, "run", "inference", "models", okKey)
	info, err := os.Stat(modelsDir)
	if err != nil {
		t.Fatalf("expected %s preserved after Delete: %v", modelsDir, err)
	}
	if got := info.Mode().Perm(); got != 0o777 {
		t.Fatalf("%s perm = %#o, want 0o777", modelsDir, got)
	}
}
