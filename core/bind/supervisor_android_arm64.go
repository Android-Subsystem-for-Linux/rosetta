//go:build android && arm64 && cgo

package bind

import (
	"github.com/LukeXeon/rosetta/core/pkg/supervisor"
)

// NewSupervisor 创建 supervisor(:supervisor 进程内唯一实例)。
// Go 只做决策与台账;全部 binder/framework 操作由 Kotlin 辅助层驱动。
// supervisor 包与 bind 包一同进入 gomobile bind 目标集(跨包引用成立的前提)。
func NewSupervisor(dataDir string) (*supervisor.Supervisor, error) {
	return supervisor.New(dataDir)
}
