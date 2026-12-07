//go:build android && arm64 && cgo

// Package bind exposes the Go entry points that Kotlin calls through gomobile.
package bind

import (
	"bytes"
	"context"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/roles/sentry"
)

// SentryBootAsync 是 ISentry.initialize 的首启语义入口(Kotlin SentryRole 调用):
// 按 specJson 与 encoded Rootfs 准备平台与文件源,返回可被 gomobile 方法驱动的角色对象。
func SentryBootAsync(
	containerID, dataDir, specJSON string,
	rootfs []byte,
	session proxy.SentryHostProxy,
	cb sentry.SentryCompletion,
) goasync.CancelHandle {
	rootfsCopy := bytes.Clone(rootfs)
	return goasync.Run(cb.Resolve, cb.Reject, func(context.Context) (*sentry.Sentry, error) {
		return sentry.Boot(containerID, dataDir, specJSON, rootfsCopy, session, session)
	})
}
