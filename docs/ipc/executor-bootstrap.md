# Executor 引导消息

[文档目录](../README.md) · [生成](../development/protobuf.md) · [原生调用边界](native-bindings.md) · [术语表](../guide/glossary.md)

**引导配置和就绪结果各只有一份 proto 定义。Go、Kotlin、Rust 使用生成类型，没有手写字段镜像。FD 与 Binder 代理由原接口交付。**

```mermaid
flowchart TB
    Schema["顶层 proto<br/>hosted/executor.proto"] --> Go["Go 生成类型"]
    Schema --> JVM["JVM 生成类型"]
    Schema --> Rust["prost 生成类型"]
    Go -->|"一次 PB 编码 / gomobile"| Adapter["Sentry Kotlin<br/>一次解析"]
    Adapter -->|"PB 对象 + PFD / Binder"| Executor["Executor Kotlin"]
    Executor -->|"一次 PB 编码 / UniFFI"| Engine["Rust 解码并接管 FD"]
    JVM -.-> Adapter
    JVM -.-> Executor
    Rust -.-> Engine
```

## 消息与接口

唯一源为 `contracts/proto/rosetta/hosted/executor.proto`，package 为 `rosetta.hosted`。`ExecutorBootstrap` 只携带单次附着的运行时参数，不包含 Android 组件、槽位或执行端选定的实际基址；静态 stub 逻辑布局与上游 systrap 常量由 `tools/hosted-abi` 在编译期从 Go 源码直接生成给 Rust。

| ExecutorBootstrap 字段 | Protobuf 类型 | 含义 |
|---|---|---|
| minimum_capacity | uint64 | 已承诺的最小 guest 窗口容量 |
| syscall_file_offset | uint64 | 原 syscall 共享页的文件偏移 |
| syscall_sysmsg_id | uint32 | 分配给 syscall 线程的 sysmsg 槽号（与 `createThread`/`startThread` 同域） |
| memory_file_id | int32 | Sentry 的引导 MemoryFile FD 数字，作为源关联键 |
| memory_descriptor_id | uint64 | 本次引导资源编号 |
| deep_sleep_ticks | uint64 | 原 systrap 深睡阈值 |
| maximum_threads | uint32 | 原生线程总数，包含 syscall 线程 |
| hwcap1 | uint64 | 既有宿主指令能力位 |
| thread_priority | int32 | 原生执行线程的宿主 nice：沿用上游 systrap 初始化线程 nice+1 的规则，执行端在线程出生时设置；guest 的 nice 由虚拟内核维护 |

| ExecutorReady 字段 | Protobuf 类型 | 含义 |
|---|---|---|
| capacity | uint64 | 原生窗口容量 |
| pid | int32 | Executor PID |
| syscall_tid | int32 | syscall 辅助线程 TID |

| 边界 | 输入 / 返回 |
|---|---|
| Go → Kotlin `SpawnAddressSpace` | `ExecutorBootstrap` PB bytes，memory/control/kill FD；返回原 AddressSpaceProxy |
| Binder `spawnAddressSpace / attach` | [Envelope](binder.md#消息传输) 包装引导配置和就绪消息。FD 用 ParcelFileDescriptor |
| Kotlin → Rust `Executor` | `ExecutorBootstrap` PB bytes，按 memory/control/kill 顺序交付的 FD 列表、trusted UID 与持久缓存目录 `<Context.codeCacheDir>/shim` |
| Rust → Kotlin `ready` | `ExecutorReady` PB bytes，Kotlin 解析为原 PB 类型 |
| Kotlin → Go `AddressSpaceProxy.Ready` | 同一 `ExecutorReady` PB bytes |

gomobile 与 UniFFI 的 bytes 是生成消息的传输编码。Go 与 Rust 内部直接使用生成类型。

缓存目录只来自 Kotlin 的 Context，不进入 Go 构造的 PB；执行端在它下面按 group 建子目录，见[持久缓存的文件](../shim/cache.md#持久缓存的文件)。缓存身份由源码与编译条件决定，不进入 Worker 出生参数。

信号 pipe 的创建、绑定、移交和回收见[执行端信号](executor-signals.md)。

PB 仅在实例引导和就绪交接时使用，不进入 mmap、sysmsg 或执行热路径。Rust 先接管全部 FD，再解码和验证；解码失败、重复 attach、无效布局均关闭本次传入 FD。就绪消息解析失败则终止已创建实例并等待原 Binder 死亡；未取得原实例回执时的引导分配遵循[最终退役的失败语义](../workers/executor-pool.md#最终退役)。Binder 代理身份、FD 所有权和现有容量承诺保持原规则。

## 实现位置

| 文件 | 职责 |
|---|---|
| `contracts/proto/rosetta/hosted/executor.proto` | 唯一 schema；Go 由 `//runtime/core/sentry/api:hosted` 在 Bazel 输出树生成，JVM 由 `//contracts/proto:proto_jvm` 生成，Rust 由 `runtime/core/shim/build.rs` 经 `prost-build` 生成到 `OUT_DIR` |
| `runtime/core/sentry/pkg/sentry/platform/systrap/stubhost_arm64.go` | 定义 hosted stub 静态布局常量并构造 `ExecutorBootstrap` |
| `tools/hosted-abi/main.go` | 在编译期从 Go 源码向 Rust 导出上游 systrap 与 hosted stub 布局常量 |
| `runtime/core/sentry/pkg/hosted/host/host.go` | 经 `SentryHostProxy.SpawnAddressSpace` 交付，解析 `ExecutorReady` 并核对容量 |
| `runtime/core/android/.../SentryHostBinderAdapter.kt`、`ExecutorRole.kt` | 只包装或转交原 PB 对象；容量承诺在 Sentry 的 Go 侧完成 |
| `runtime/core/shim/src/bootstrap.rs` | 编译期核对 Go ABI 布局、校验运行时引导参数并派生各协议区地址；UniFFI 边界编解码 |

## 同类结构的取舍

| 结构 | 处理 |
|---|---|
| 引导配置与就绪结果 | 各只有一份生成类型 ExecutorBootstrap / ExecutorReady |
| ExecutorUsage / ExecRequest | 使用单源 PB；OCI root/bind 没有挂载批次消息 |
| StateSnapshot / SentryState / WorkerInfo | 分别是 Go 内核运行状态、Sentry 经 Binder 报告的容器状态和 Supervisor 的 Worker 记录；状态需要转换，不是同一消息的镜像 |
| systrap 共享结构与 FilesUpdated 参数 | 保持原协议与类型化参数，不改为 PB 字节容器 |
| WorkerLaunch 与角色参数 | Kotlin 管理模型；数据库继续 JSON，不因本次引导消息调整持久化 |
