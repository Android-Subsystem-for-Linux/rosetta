//go:build android && arm64

// Package proxy 声明宿主实现的反向绑定接口:
// binder 对象的 Go 视图(gomobile 反向绑定,双向对象引用)。
// FD 以 int64 穿越,引导配置类型化;Binder 对象不出 Kotlin 层。
package proxy

// AddressSpaceProxy 是 IExecutor binder 的 Go 视图。
type AddressSpaceProxy interface {
	// ID is an opaque management correlation key, never an Android component.
	ID() string
	// Detach 拆除地址空间(停执行线程、释放 systrap 上下文)。
	Detach() error
	// Capacity 是 attach 握手回报的 guest 窗口容量。
	Capacity() int64
	PID() int64
	SyscallTID() int64
	CreateThread(sysmsgID int64) (int64, error)
	StartThread(sysmsgID int64) error
}

// ExecutorConfig 是运行端的一次性引导输入,地址使用上游 stub 的逻辑
// 布局。它不包含宿主组件、Android 槽位或执行进程选定的基址。
type ExecutorConfig struct {
	MinimumCapacity    int64
	StubStart          int64
	StubEnd            int64
	ContextQueue       int64
	ContextRegion      int64
	SpinningQueue      int64
	SysmsgStack        int64
	PerThreadMemory    int64
	SharedStackOffset  int64
	MessageOffset      int64
	SyscallFileOffset  int64
	SyscallStubAddress int64
	MemoryFileID       int64
	DeepSleepTicks     int64
	MaximumThreads     int64
	HWCap1             int64
	HWCap2             int64
	ThreadPriority     int64
}

// GoferProxy 是 IGofer binder 的 Go 视图。
type GoferProxy interface {
	// AttachMounts 按挂载源建立 LISAFS 服务;sourcesJSON 为
	// [{path,readOnly,hostUDS,hostFifo}],返回 [{fd,isFile}] JSON。
	// fd 所有权随返回值移交(Kotlin 边界 detachFd)。
	AttachMounts(sourcesJSON string) (string, error)
}

// SentryHostProxy 是 ISentryHost binder 的 Go 视图。
type SentryHostProxy interface {
	// SpawnAddressSpace 请求 supervisor 拉起 executor 并交付 memoryFile 和 FD 通道,
	// 返回地址空间代理(容量经 Capacity() 取)。
	SpawnAddressSpace(config *ExecutorConfig, memoryFileFD, controlFD int64) (AddressSpaceProxy, error)
	// SpawnGofer 请求 supervisor 拉起 gofer,返回其代理。
	SpawnGofer() (GoferProxy, error)
	// ContainerExited 上报 guest init 死亡(supervisor 落库并 reap)。
	ContainerExited(code int64)
}

// HostPlatformProxy resolves one Supervisor-wide capability independently of a container.
type HostPlatformProxy interface {
	ResolveMemoryBackend(sampleFD int64) (int64, error)
}
