//go:build android && arm64 && cgo

// Package role 运行 Android Service 获得的 Go worker 角色。
package role

import (
	"context"
	"fmt"
	"time"

	"github.com/LukeXeon/rosetta/core/internal/a64shim"
	"github.com/LukeXeon/rosetta/core/pkg/workers/executor"
	"github.com/LukeXeon/rosetta/core/pkg/workers/rendezvous"
)

// ServeExecutor 建立本 Service PID 的执行端，再向 sentry 报到。
// 装配超时即返回错误；Kotlin 角色循环据此结束进程并释放所有权锁。
func ServeExecutor(ctx context.Context, workerID, containerID, sentryEndpoint, nonce string) error {
	if workerID == "" || containerID == "" || sentryEndpoint == "" || nonce == "" {
		return fmt.Errorf("executor 角色参数不完整")
	}
	runtime, err := executor.NewRuntime(workerID, containerID, nonce)
	if err != nil {
		return err
	}
	serveCtx, cancelServe := context.WithCancel(ctx)
	defer cancelServe()
	serveDone := make(chan error, 1)
	go func() { serveDone <- runtime.Start(serveCtx) }()
	defer func() {
		stopCtx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		_ = runtime.Stop(stopCtx)
	}()
	window, err := a64shim.Window()
	if err != nil {
		return err
	}
	attachCtx, cancelAttach := context.WithTimeout(serveCtx, 30*time.Second)
	defer cancelAttach()
	if err := rendezvous.Announce(attachCtx, sentryEndpoint, rendezvous.Announcement{
		ContainerID: containerID, WorkerID: workerID,
		Endpoint: "passthrough:///rosetta.worker." + workerID,
		GuestLo:  window.Lo, GuestHi: window.Hi,
	}, nonce); err != nil {
		return fmt.Errorf("executor 向 sentry 报到: %w", err)
	}
	if err := runtime.WaitAttached(attachCtx); err != nil {
		return fmt.Errorf("executor 等待 systrap 地址空间装配: %w", err)
	}
	select {
	case <-runtime.Done():
		return nil
	case err := <-serveDone:
		return err
	case <-ctx.Done():
		return ctx.Err()
	}
}
