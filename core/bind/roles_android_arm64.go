//go:build android && arm64 && cgo

// Package bind exposes the Worker role bootstraps to gomobile.
package bind

import (
	"github.com/LukeXeon/rosetta/core/pkg/hosted/proxy"
	"github.com/LukeXeon/rosetta/core/pkg/roles/gofer"
	"github.com/LukeXeon/rosetta/core/pkg/roles/sentry"
)

// SentryBoot 是 ISentry.initialize 的首启语义入口(Kotlin SentryStub 调用):
// 按 specJson 准备平台与文件源,返回可被 gomobile 方法驱动的角色对象。
func SentryBoot(containerID, dataDir, specJSON string, session proxy.SentryHostProxy) (*sentry.Sentry, error) {
	return sentry.Boot(containerID, dataDir, specJSON, session)
}

// GoferBoot starts the file service with the same FileBackend source as directfs.
func GoferBoot(dataDir string) (*gofer.Gofer, error) {
	return gofer.Boot(dataDir)
}
