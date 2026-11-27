//go:build android && arm64 && cgo

package bind

import "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/engine"

// EngineStart 在 engine Worker 进程启动 dockerd(Kotlin EngineRole 调用)。
// host 把 containerd task 映射到子 Sentry 的 ISentry;日志由 engine 直接写 logcat。
func EngineStart(root, dataDir, apiSocket, platformList string, host engine.Host) (*engine.Daemon, error) {
	return engine.Start(root, dataDir, apiSocket, platformList, host)
}
