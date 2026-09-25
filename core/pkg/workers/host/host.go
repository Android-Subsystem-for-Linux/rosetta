//go:build linux || android

// Package host 把 gVisor 地址空间请求接到 Android worker 进程，不感知 Kotlin 槽位。
package host

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"sync"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/workers/executor"
	"github.com/LukeXeon/rosetta/core/pkg/workers/rendezvous"
)

type SpawnRPC interface {
	SpawnWorker(context.Context, string, string, string, string, string, string) (bool, error)
}

type Host struct {
	containerID string
	spawner     SpawnRPC
	runtime     *rendezvous.Runtime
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
func (h *Host) Stop(ctx context.Context) error  { return h.runtime.Stop(ctx) }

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

// Attach 在申请 Kotlin 进程前登记一次性 nonce；新进程主动报到后
// 才向具体实例交付 systrap 共享页和有序 FD 通道。
func (h *Host) Attach(ctx context.Context, queueFD, contextsFD, syscallFD, courierFD, nativeThreads int) (*Attachment, error) {
	bounded, cancel := context.WithTimeout(ctx, 150*time.Second)
	defer cancel()
	nonce, err := randomToken()
	if err != nil {
		return nil, err
	}
	requestID, err := randomToken()
	if err != nil {
		return nil, err
	}
	waiter, err := h.runtime.Broker().Expect(bounded, h.containerID, nonce)
	if err != nil {
		return nil, err
	}
	defer waiter.Cancel()
	exhausted, err := h.spawner.SpawnWorker(bounded, "executor", h.containerID,
		h.runtime.Endpoint(), nonce, "", requestID)
	if err != nil {
		return nil, err
	}
	if exhausted {
		return nil, fmt.Errorf("host: Android worker 名额已满")
	}
	announcement, err := waiter.Wait()
	if err != nil {
		return nil, err
	}
	client, err := executor.NewClient(bounded, announcement.WorkerID)
	if err != nil {
		return nil, err
	}
	lo, hi, err := client.Attach(bounded, h.containerID, nonce, nativeThreads,
		queueFD, contextsFD, syscallFD, courierFD)
	if err != nil {
		_ = client.Close()
		return nil, err
	}
	if lo != announcement.GuestLo || hi != announcement.GuestHi {
		_ = client.Detach(bounded, h.containerID, nonce)
		_ = client.Close()
		return nil, fmt.Errorf("host: worker 地址窗在报到与装配间变化")
	}
	return &Attachment{
		WorkerID: announcement.WorkerID, GuestLo: lo, GuestHi: hi,
		client: client, containerID: h.containerID, nonce: nonce,
	}, nil
}
