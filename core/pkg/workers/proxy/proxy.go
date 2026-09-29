//go:build android && arm64

// Package proxy 声明 Kotlin WorkerHost 实现的反向绑定接口:
// binder 对象的 Go 视图(gomobile 反向绑定,双向对象引用)。
// fd 以 int64 穿越;复合结构 JSON 化;binder 对象不出 Kotlin 层。
package proxy

// AddressSpaceProxy 是 IAddressSpace binder 的 Go 视图。
type AddressSpaceProxy interface {
	// Detach 拆除地址空间(停执行线程、释放 systrap 上下文)。
	Detach() error
	// Capacity 是 attach 握手回报的 guest 窗口容量。
	Capacity() int64
}

// GoferProxy 是 IGofer binder 的 Go 视图。
type GoferProxy interface {
	// AttachMounts 按挂载源建立 LISAFS 服务;sourcesJson 为
	// [{path,readOnly}],返回 [{fd,isFile}] JSON。
	// fd 所有权随返回值移交(Kotlin 边界 detachFd)。
	AttachMounts(sourcesJson string) (string, error)
}

// SentrySessionProxy 是 ISentrySession binder 的 Go 视图。
type SentrySessionProxy interface {
	// SpawnAddressSpace 请求 supervisor 拉起 executor 并交付 systrap 四 fd,
	// 返回地址空间代理(容量经 Capacity() 取)。
	SpawnAddressSpace(queueFD, contextsFD, syscallFD, courierFD int64) (AddressSpaceProxy, error)
	// SpawnGofer 请求 supervisor 拉起 gofer,返回其代理。
	SpawnGofer() (GoferProxy, error)
	// ContainerExited 上报 guest init 死亡(supervisor 落库并 reap)。
	ContainerExited(code int64)
}
