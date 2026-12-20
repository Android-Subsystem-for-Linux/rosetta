//go:build android && arm64 && cgo

// Package bind exposes the Go entry points that Kotlin calls through gomobile.
package bind

import (
	"bytes"
	"context"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/proxy"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/trades/sentry"
)

// SentryBootAsync 是 SentryControl.initialize 的首启语义入口(Kotlin SentryTrade 调用):
// 按 specJson 与 encoded Rootfs 准备平台与文件源,返回可被 gomobile 方法驱动的工种对象。
func SentryBootAsync(
	containerID, dataDir, specJSON string,
	rootfs []byte,
	session proxy.SentryHostProxy,
	cb sentry.SentryCompletion,
) goasync.CancelHandle {
	rootfsCopy := bytes.Clone(rootfs)
	return goasync.Run(cb.Resolve, cb.Reject, func(ctx context.Context) (*sentry.Sentry, error) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		s, err := sentry.Boot(containerID, dataDir, specJSON, rootfsCopy, session, session)
		if err != nil {
			return nil, err
		}
		if err := ctx.Err(); err != nil {
			_ = goasync.AwaitVoid(context.Background(), s.StopAsync)
			return nil, err
		}
		return s, nil
	})
}
