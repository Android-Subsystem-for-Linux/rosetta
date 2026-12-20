//go:build android && arm64

// Package proxy 声明宿主实现的反向绑定接口:
// Kotlin 只承载 Employee 生命周期（创建、重要绑定、等待原 EmployeeControl Binder 死亡）与
// APK 资源接口；IExecutor RPC 由 Go 侧通过 libbinder_ndk 直连执行端。
package proxy

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"

// SpawnedExecutorCompletion receives the spawned executor employee from the host.
type SpawnedExecutorCompletion interface {
	Resolve(value SpawnedExecutor)
	Reject(msg string, canceled bool)
}

// SpawnedExecutor 是宿主保留重要绑定的 executor Employee 句柄。
type SpawnedExecutor interface {
	// ID is an opaque management correlation key, never an Android component.
	ID() string
	// TakeBinder transfers ownership of a +1 strong-referenced AIBinder* (as int64)
	// created via AIBinder_fromJavaBinder; returns 0 if already taken.
	TakeBinder() int64
	// DetachAsync waits for the original EmployeeControl Binder to die. The caller revokes
	// its kill pipe first; a transport error or timeout is never proof of death.
	DetachAsync(cb goasync.VoidCompletion) goasync.CancelHandle
	// AbortAsync requests Boss stop for an executor whose kill pipe may not
	// be armed yet, then waits for the original EmployeeControl Binder to die.
	AbortAsync(cb goasync.VoidCompletion) goasync.CancelHandle
}

// ProcessHost starts executors, wakes shared singleton trades, and receives the guest init's exit status.
type ProcessHost interface {
	// SpawnExecutorAsync 请求 Boss 拉起 executor 并建立重要绑定。
	SpawnExecutorAsync(nativeThreads int64, cb SpawnedExecutorCompletion) goasync.CancelHandle
	// EnsureSingletonAsync 请求 Boss 按需唤醒或自愈共享单例工种（如 codec、camera、bluetooth）。
	EnsureSingletonAsync(tradeKey string, cb goasync.VoidCompletion) goasync.CancelHandle
	// ContainerExited 上报 guest init 的退出码,由 Kotlin 交给监听者与 Boss 的记录。
	ContainerExited(code int64)
}

// SentryHostProxy is the Android binding for process callbacks and APK assets.
type SentryHostProxy interface {
	ProcessHost
	AssetFiles
}
