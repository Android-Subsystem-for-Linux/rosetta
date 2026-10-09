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
func SentryBoot(containerID, cacheRoot, dbFile, specJSON string, session proxy.SentryHostProxy) (*sentry.Sentry, error) {
	return sentry.Boot(containerID, cacheRoot, dbFile, specJSON, session)
}

// GoferBoot starts the original file service without a metadata DB bootstrap.
func GoferBoot() (*gofer.Gofer, error) { return gofer.Boot() }
