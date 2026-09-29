package supervisor

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"sync"
)

func newWorkerID() (string, error) {
	var b [8]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return "w" + hex.EncodeToString(b[:]), nil
}

// ProtocolVersion 供 runsc 桥握手校验。
const ProtocolVersion = 1

// SpawnTicket 是 Go 决策的原始类型回包:Kotlin 据此做 bind plumbing。
type SpawnTicket struct {
	Slot       int64
	ParamsJson string
}

type Supervisor struct {
	store *store

	mu         sync.Mutex
	containers map[string]*Container

	// guest 窗口容量锚:首个 executor attach 的容量为锚,之后只许相等或更大。
	capacityAnchor int64
}

func New(dataDir string) (*Supervisor, error) {
	st, err := openStore(dataDir)
	if err != nil {
		return nil, err
	}
	return &Supervisor{store: st, containers: make(map[string]*Container)}, nil
}

func (s *Supervisor) Close() error { return s.store.Close() }

func (s *Supervisor) Version() int64 { return ProtocolVersion }

// spawnTicket 是统一的"决策+台账"步骤:分配 workerId/槽位并返回
// Kotlin bind 所需的全部 SpawnParams(JSON)。对象流不在此发生。
func (s *Supervisor) spawnTicket(role, containerID, specJSON string, nativeThreads int) (*SpawnTicket, error) {
	workerID, err := newWorkerID()
	if err != nil {
		return nil, err
	}
	w := &Worker{ID: workerID, Role: role, ContainerID: containerID,
		State: WorkerStarting, RequestID: workerID, NativeThreads: nativeThreads}
	if err := s.store.allocateSlot(context.Background(), w); err != nil {
		return nil, err
	}
	params, _ := json.Marshal(map[string]any{
		"workerId": workerID, "role": role, "containerId": containerID,
		"requestId": workerID, "nativeThreads": nativeThreads, "specJson": specJSON,
	})
	return &SpawnTicket{Slot: int64(w.Slot), ParamsJson: string(params)}, nil
}

// RecoverList 输出需要认养的 worker 台账(JSON),供 Kotlin 逐个
// 重绑并 attach;含 sentry 认养必需的 specJson(join containers)。
func (s *Supervisor) RecoverList() (string, error) {
	ctx := context.Background()
	workers, err := s.store.workers(ctx)
	if err != nil {
		return "", err
	}
	type entry struct {
		WorkerID      string `json:"workerId"`
		Slot          int    `json:"slot"`
		Role          string `json:"role"`
		ContainerID   string `json:"containerId"`
		RequestID     string `json:"requestId"`
		NativeThreads int    `json:"nativeThreads"`
		SpecJSON      string `json:"specJson,omitempty"`
	}
	var out []entry
	for _, w := range workers {
		if w.State == WorkerDead {
			continue
		}
		e := entry{w.ID, w.Slot, w.Role, w.ContainerID, w.RequestID, w.NativeThreads, ""}
		if w.Role == RoleSentry && w.ContainerID != "" {
			if c, err := s.store.container(ctx, w.ContainerID); err == nil && c != nil {
				e.SpecJSON = c.SpecJSON
			}
		}
		out = append(out, e)
	}
	if out == nil {
		out = []entry{}
	}
	buf, err := json.Marshal(out)
	return string(buf), err
}

// MarkWorkerRecovered 是认养成功落账;sentry 角色由 Kotlin 先经
// attach+state() 对账,空状态(新进程冒充)应走 MarkWorkerDead。
func (s *Supervisor) MarkWorkerRecovered(workerID string) error {
	return s.store.markWorker(context.Background(), workerID, WorkerReady, 0)
}

// MarkWorkerDead 处理 worker 死亡(Kotlin 死亡回调/reap/认养失败):
// 落库;sentry 死亡传播为容器死亡并广播 onExit。
func (s *Supervisor) MarkWorkerDead(workerID string) {
	ctx := context.Background()
	w, err := s.store.worker(ctx, workerID)
	if err != nil || w == nil {
		return
	}
	_ = s.store.markWorker(ctx, workerID, WorkerDead, 0)
	if w.Role == RoleSentry && w.ContainerID != "" {
		_ = s.store.setContainerState(ctx, w.ContainerID,
			[]int{ContainerCreating, ContainerCreated, ContainerRunning, ContainerPaused},
			ContainerStopped, 137)
		if c := s.GetContainer(w.ContainerID); c != nil {
			c.fireExit(137)
		}
		// TODO(阶段3): reap 关联 gofer/executor worker。
	}
}

func (s *Supervisor) GetContainer(id string) *Container {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.containers[id]
}

func (s *Supervisor) ListContainers() (string, error) {
	rows, err := s.store.containers(context.Background())
	if err != nil {
		return "", err
	}
	type info struct {
		ContainerID    string `json:"containerId"`
		State          int    `json:"state"`
		ExitCode       int32  `json:"exitCode"`
		SentryWorkerID string `json:"sentryWorkerId"`
	}
	infos := make([]info, 0, len(rows))
	for _, r := range rows {
		infos = append(infos, info{r.ID, r.Status, r.ExitCode, r.SentryWork})
	}
	out, err := json.Marshal(infos)
	return string(out), err
}

func (s *Supervisor) ListWorkers() (string, error) {
	workers, err := s.store.workers(context.Background())
	if err != nil {
		return "", err
	}
	type info struct {
		WorkerID    string `json:"workerId"`
		Slot        int    `json:"slot"`
		Role        string `json:"role"`
		ContainerID string `json:"containerId"`
		PID         int    `json:"pid"`
		State       int    `json:"state"`
	}
	infos := make([]info, 0, len(workers))
	for _, w := range workers {
		infos = append(infos, info{w.ID, w.Slot, w.Role, w.ContainerID, w.PID, w.State})
	}
	out, err := json.Marshal(infos)
	return string(out), err
}
