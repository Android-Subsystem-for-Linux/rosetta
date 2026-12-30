//go:build android && arm64

// Package proxy 声明宿主实现的反向绑定接口:
// Kotlin 只承载 Employee 生命周期（创建、重要绑定、等待原 EmployeeControl Binder 死亡）与
// APK 资源接口；IExecutor RPC 由 Go 侧通过 libbinder_ndk 直连执行端。
package proxy

import "context"

// SpawnedExecutor 是宿主保留重要绑定的 executor Employee 句柄。
//
//gobind:export
type SpawnedExecutor interface {
	// ID is an opaque management correlation key, never an Android component.
	ID() string
	// TakeBinder transfers ownership of a +1 strong-referenced AIBinder* (as int64)
	// created via AIBinder_fromJavaBinder; returns 0 if already taken.
	TakeBinder() int64
	// Detach waits for the original EmployeeControl Binder to die. The caller revokes
	// its kill pipe first; a transport error or timeout is never proof of death.
	Detach(ctx context.Context) error
	// Abort requests Supervisor stop for an executor whose kill pipe may not
	// be armed yet, then waits for the original EmployeeControl Binder to die.
	Abort(ctx context.Context) error
}

// ProcessHost starts executors, wakes shared singleton Employees, and receives the guest init's exit status.
//
//gobind:export
type ProcessHost interface {
	// SpawnExecutor 请求 Supervisor 拉起 executor 并建立重要绑定。
	SpawnExecutor(ctx context.Context, nativeThreads int64) (SpawnedExecutor, error)
	// EnsureSingleton 请求 Supervisor 按需唤醒或自愈共享单例 Employee（如 codec、camera、bluetooth、inference）。
	EnsureSingleton(ctx context.Context, employeeType string) error
	// ContainerExited 上报 guest init 的退出码,由 Kotlin 交给监听者与 Supervisor 的记录。
	ContainerExited(code int64)
}

// SentryHostProxy is the Android binding for process callbacks, APK assets, and USB host access.
//
//gobind:export
type SentryHostProxy interface {
	ProcessHost
	AssetFiles
	USBHost
}
