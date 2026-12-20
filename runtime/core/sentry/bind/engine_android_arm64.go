//go:build android && arm64 && cgo

package bind

import (
	"context"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/engine"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
)

// EngineStartAsync 在 engine Employee 进程启动 dockerd(Kotlin EngineTrade 调用)。
// host 把 containerd task 映射到子 Sentry 的 SentryControl;日志由 engine 直接写 logcat。
func EngineStartAsync(
	root, dataDir, apiSocket, platformList string,
	host engine.Host,
	cb engine.DaemonCompletion,
) goasync.CancelHandle {
	return goasync.Run(cb.Resolve, cb.Reject, func(ctx context.Context) (*engine.Daemon, error) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		d, err := engine.Start(root, dataDir, apiSocket, platformList, host)
		if err != nil {
			return nil, err
		}
		if err := ctx.Err(); err != nil {
			_ = goasync.AwaitVoid(context.Background(), d.StopAsync)
			return nil, err
		}
		return d, nil
	})
}
