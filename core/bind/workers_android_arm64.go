//go:build android && arm64 && cgo

package bind

import (
	"encoding/json"
	"fmt"

	"github.com/LukeXeon/rosetta/core/pkg/workers/gofer"
	"github.com/LukeXeon/rosetta/core/pkg/workers/proxy"
	"github.com/LukeXeon/rosetta/core/pkg/workers/sentry"
)

type sentryParams struct {
	WorkerID    string `json:"workerId"`
	ContainerID string `json:"containerId"`
	CacheRoot   string `json:"cacheRoot"`
	SpecJSON    string `json:"specJson"`
}

// SentryBoot 是 ISentry.attach 的首启语义入口(Kotlin SentryStub 调用):
// 按 specJson 准备平台与文件源,返回可被 gomobile 方法驱动的角色对象。
func SentryBoot(paramsJSON string, session proxy.SentrySessionProxy) (*sentry.Worker, error) {
	var params sentryParams
	if err := json.Unmarshal([]byte(paramsJSON), &params); err != nil {
		return nil, fmt.Errorf("bind: sentry 参数: %w", err)
	}
	return sentry.Boot(params.WorkerID, params.ContainerID, params.CacheRoot, params.SpecJSON, session)
}

type goferParams struct {
	ContainerID string `json:"containerId"`
	DBFile      string `json:"dbFile"`
}

// GoferBoot 拉起 gofer worker(Kotlin GoferStub 首个 attachMounts 前调用)。
func GoferBoot(paramsJSON string) (*gofer.Worker, error) {
	var params goferParams
	if err := json.Unmarshal([]byte(paramsJSON), &params); err != nil {
		return nil, fmt.Errorf("bind: gofer 参数: %w", err)
	}
	return gofer.Boot(params.ContainerID, params.DBFile)
}
