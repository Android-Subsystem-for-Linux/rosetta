//go:build android && arm64 && cgo

// Package bind exposes the Go entry points that Kotlin calls through gomobile.
package bind

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/roles/sentry"
)

// SentryBoot 是 ISentry.initialize 的首启语义入口(Kotlin SentryStub 调用):
// 按 specJson 与 encoded Rootfs 准备平台与文件源,返回可被 gomobile 方法驱动的角色对象。
func SentryBoot(containerID, dataDir, specJSON string, rootfs []byte, session proxy.SentryHostProxy) (*sentry.Sentry, error) {
	return sentry.Boot(containerID, dataDir, specJSON, rootfs, session, session)
}
