//go:build android && arm64 && cgo

package role

import (
	"context"
	"fmt"
	"time"

	"github.com/LukeXeon/rosetta/core/internal/a64shim"
	"github.com/LukeXeon/rosetta/core/pkg/workers/gofer"
	"github.com/LukeXeon/rosetta/core/pkg/workers/rendezvous"
)

// ServeGofer 在独立 Service PID 中服务根文件系统和 bind 挂载。
// 全部 LISAFS 连接断开后返回，Kotlin 随即结束该 worker 进程。
func ServeGofer(ctx context.Context, workerID, containerID, sentryEndpoint, nonce,
	rootPath, stateDir string) error {
	if sentryEndpoint == "" || nonce == "" || rootPath == "" {
		return fmt.Errorf("gofer 角色参数不完整")
	}
	runtime, err := gofer.NewRuntime(workerID, containerID, nonce, rootPath, stateDir)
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
		return fmt.Errorf("gofer 向 sentry 报到: %w", err)
	}
	if err := runtime.WaitAttached(attachCtx); err != nil {
		return fmt.Errorf("gofer 等待挂载连接: %w", err)
	}
	disconnected := make(chan struct{})
	go func() { runtime.WaitDisconnected(); close(disconnected) }()
	select {
	case <-disconnected:
		return nil
	case err := <-serveDone:
		return err
	case <-ctx.Done():
		return ctx.Err()
	}
}
