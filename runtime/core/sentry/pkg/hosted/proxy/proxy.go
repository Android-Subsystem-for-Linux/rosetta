//go:build android && arm64

// Package proxy 声明宿主实现的反向绑定接口:
// binder 对象的 Go 视图(gomobile 反向绑定,双向对象引用)。
// 引导 FD 以 int64 穿越,挂载批次携带进程内 FD;Binder 对象不出 Kotlin 层。
package proxy

import "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"

// AddressSpaceCompletion receives the spawned AddressSpaceProxy from the host.
type AddressSpaceCompletion interface {
	Resolve(value AddressSpaceProxy)
	Reject(msg string, canceled bool)
}

// AddressSpaceProxy 是 IExecutor binder 的 Go 视图。
type AddressSpaceProxy interface {
	// ID is an opaque management correlation key, never an Android component.
	ID() string
	// DetachAsync waits for the original Worker Binder to die. The caller revokes
	// its kill pipe first; a transport error or timeout is never proof of death.
	DetachAsync(cb goasync.VoidCompletion) goasync.CancelHandle
	// Ready is the one-time ExecutorReady protobuf handshake.
	Ready() []byte
	// CreateThread borrows the nonblocking pipe receiver until Binder duplicates it.
	CreateThread(sysmsgID, interruptFD int64) (int64, error)
	StartThread(sysmsgID int64) error
}

// ProcessHost starts executors and receives the guest init's exit status.
type ProcessHost interface {
	// SpawnAddressSpaceAsync 请求 supervisor 拉起 executor 并交付 memoryFile、FD 通道和
	// 强制终止 pipe 读端, config is ExecutorBootstrap protobuf; Ready returns the typed handshake.
	SpawnAddressSpaceAsync(config []byte, memoryFileFD, controlFD, killFD int64, cb AddressSpaceCompletion) goasync.CancelHandle
	// ContainerExited 上报 guest init 的退出码,由 Kotlin 交给监听者与 supervisor 的记录。
	ContainerExited(code int64)
}

// SentryHostProxy is the Android binding for process callbacks and APK assets.
type SentryHostProxy interface {
	ProcessHost
	AssetFiles
}
