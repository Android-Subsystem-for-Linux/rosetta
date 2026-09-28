//go:build linux || android

// Package host 把 gVisor 地址空间请求接到宿主启动的 worker 进程。
package host

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"runtime"
	"sync"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/workers/executor"
	"github.com/LukeXeon/rosetta/core/pkg/workers/rendezvous"
)

type SpawnRPC interface {
	SpawnWorker(context.Context, string, string, string, string, string, string) (bool, error)
}

// NativeThreadPoolSize 为每个执行进程准备独立的原生线程池。至少两个
// 线程可使一个客体线程在纯用户态自旋时，另一个线程仍能继续执行。
func NativeThreadPoolSize() int {
	count := runtime.NumCPU()
	if count < 2 {
		return 2
	}
	if count > 16 {
		return 16
	}
	return count
}

type Host struct {
	containerID string
	spawner     SpawnRPC
	runtime     *rendezvous.Runtime
	prepareMu   sync.Mutex
	mu          sync.Mutex
	prepared    *preparedExecutor
	limit       uint64
}

type preparedExecutor struct {
	announcement rendezvous.Announcement
	client       *executor.Client
	nonce        string
}

func New(sentryID, containerID string, spawner SpawnRPC) (*Host, error) {
	if sentryID == "" || containerID == "" || spawner == nil {
		return nil, fmt.Errorf("host: sentry、容器或 spawn 服务缺失")
	}
	runtime, err := rendezvous.NewRuntime(sentryID)
	if err != nil {
		return nil, err
	}
	return &Host{containerID: containerID, spawner: spawner, runtime: runtime}, nil
}

func (h *Host) Endpoint() string                { return h.runtime.Endpoint() }
func (h *Host) Start(ctx context.Context) error { return h.runtime.Start(ctx) }

func (h *Host) Stop(ctx context.Context) error {
	h.prepareMu.Lock()
	h.mu.Lock()
	prepared := h.prepared
	h.prepared = nil
	h.mu.Unlock()
	h.prepareMu.Unlock()
	if prepared != nil {
		cancel, done := context.WithTimeout(context.Background(), 3*time.Second)
		_ = prepared.client.Detach(cancel, h.containerID, prepared.nonce)
		done()
		_ = prepared.client.Close()
	}
	return h.runtime.Stop(ctx)
}

func randomToken() (string, error) {
	var bytes [16]byte
	if _, err := rand.Read(bytes[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(bytes[:]), nil
}

type Attachment struct {
	WorkerID    string
	GuestLo     uint64
	GuestHi     uint64
	client      *executor.Client
	containerID string
	nonce       string
	closeOnce   sync.Once
	closeErr    error
}

func (a *Attachment) Close() error {
	a.closeOnce.Do(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		a.closeErr = errors.Join(
			a.client.Detach(ctx, a.containerID, a.nonce),
			a.client.Close(),
		)
	})
	return a.closeErr
}

func (a *Attachment) Check(ctx context.Context) error {
	return a.client.Check(ctx)
}

func (h *Host) prepareExecutor(ctx context.Context) (*preparedExecutor, error) {
	nonce, err := randomToken()
	if err != nil {
		return nil, err
	}
	requestID, err := randomToken()
	if err != nil {
		return nil, err
	}
	waiter, err := h.runtime.Broker().Expect(ctx, h.containerID, nonce)
	if err != nil {
		return nil, err
	}
	defer waiter.Cancel()
	exhausted, err := h.spawner.SpawnWorker(ctx, "executor", h.containerID,
		h.runtime.Endpoint(), nonce, "", requestID)
	if err != nil {
		return nil, err
	}
	if exhausted {
		return nil, fmt.Errorf("host: worker 进程容量已满")
	}
	announcement, err := waiter.Wait()
	if err != nil {
		return nil, err
	}
	if announcement.GuestLo != 0 || announcement.GuestHi == 0 {
		return nil, fmt.Errorf("host: executor 未报告从零开始的逻辑地址容量")
	}
	client, err := executor.NewClient(ctx, announcement.WorkerID)
	if err != nil {
		return nil, err
	}
	return &preparedExecutor{announcement: announcement, client: client, nonce: nonce}, nil
}

// PrepareInitial 先让首个 executor 在自己的 PID 内实际预留地址窗。
// sentry 仅承诺其逻辑上限，不接收或保存 executor 的宿主基址。
func (h *Host) PrepareInitial(ctx context.Context) (uint64, error) {
	h.prepareMu.Lock()
	defer h.prepareMu.Unlock()
	h.mu.Lock()
	if h.limit != 0 {
		limit := h.limit
		h.mu.Unlock()
		return limit, nil
	}
	h.mu.Unlock()
	bounded, cancel := context.WithTimeout(ctx, 150*time.Second)
	defer cancel()
	prepared, err := h.prepareExecutor(bounded)
	if err != nil {
		return 0, err
	}
	h.mu.Lock()
	h.prepared = prepared
	h.limit = prepared.announcement.GuestHi
	limit := h.limit
	h.mu.Unlock()
	return limit, nil
}

// Attach 交付 systrap 共享页和有序 FD 通道。首个实例复用已预留的
// worker；后续实例的实际容量须覆盖同一逻辑上限。
func (h *Host) Attach(ctx context.Context, queueFD, contextsFD, syscallFD, courierFD, nativeThreads int) (*Attachment, error) {
	bounded, cancel := context.WithTimeout(ctx, 150*time.Second)
	defer cancel()
	h.prepareMu.Lock()
	h.mu.Lock()
	prepared := h.prepared
	h.prepared = nil
	limit := h.limit
	h.mu.Unlock()
	var err error
	if prepared == nil {
		prepared, err = h.prepareExecutor(bounded)
	}
	if err != nil {
		h.prepareMu.Unlock()
		return nil, err
	}
	client := prepared.client
	announcement := prepared.announcement
	nonce := prepared.nonce
	if limit == 0 {
		limit = announcement.GuestHi
		h.mu.Lock()
		if h.limit == 0 {
			h.limit = limit
		} else {
			limit = h.limit
		}
		h.mu.Unlock()
	}
	if announcement.GuestHi < limit {
		h.prepareMu.Unlock()
		_ = client.Detach(bounded, h.containerID, nonce)
		_ = client.Close()
		return nil, fmt.Errorf("host: 新 executor 的逻辑容量小于已承诺上限")
	}
	h.prepareMu.Unlock()
	lo, hi, err := client.Attach(bounded, h.containerID, nonce, nativeThreads,
		queueFD, contextsFD, syscallFD, courierFD)
	if err != nil {
		_ = client.Detach(bounded, h.containerID, nonce)
		_ = client.Close()
		return nil, err
	}
	if lo != announcement.GuestLo || hi != announcement.GuestHi || hi < limit {
		_ = client.Detach(bounded, h.containerID, nonce)
		_ = client.Close()
		return nil, fmt.Errorf("host: worker 地址窗在报到与装配间变化")
	}
	return &Attachment{
		WorkerID: announcement.WorkerID, GuestLo: 0, GuestHi: limit,
		client: client, containerID: h.containerID, nonce: nonce,
	}, nil
}
