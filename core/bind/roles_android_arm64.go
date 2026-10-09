//go:build android && arm64 && cgo

// Package bind exposes the Worker role bootstraps to gomobile.
package bind

import (
	"encoding/json"
	"fmt"

	"github.com/LukeXeon/rosetta/core/pkg/hosted/proxy"
	"github.com/LukeXeon/rosetta/core/pkg/roles/gofer"
	"github.com/LukeXeon/rosetta/core/pkg/roles/sentry"
)

type sentryParams struct {
	ContainerID string `json:"containerId"`
	CacheRoot   string `json:"cacheRoot"`
	DBFile      string `json:"dbFile"`
	SpecJSON    string `json:"specJson"`
}

// SentryBoot 是 ISentry.initialize 的首启语义入口(Kotlin SentryStub 调用):
// 按 specJson 准备平台与文件源,返回可被 gomobile 方法驱动的角色对象。
func SentryBoot(paramsJSON string, session proxy.SentryHostProxy) (*sentry.Sentry, error) {
	var params sentryParams
	if err := json.Unmarshal([]byte(paramsJSON), &params); err != nil {
		return nil, fmt.Errorf("bind: sentry 参数: %w", err)
	}
	return sentry.Boot(params.ContainerID, params.CacheRoot, params.DBFile, params.SpecJSON, session)
}

// GoferBoot starts the original file service without a metadata DB bootstrap.
func GoferBoot() (*gofer.Gofer, error) { return gofer.Boot() }
