# Executor 引导消息

[文档目录](../README.md) · [生成](../development/protobuf.md) · [原生调用边界](native-bindings.md)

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

唯一源为 `proto/src/main/proto/rosetta/hosted/executor.proto`，package 为 `rosetta.hosted`。`ExecutorBootstrap` 描述上游 stub 布局，不包含 Android 组件、槽位或执行端选定的实际基址。

| ExecutorBootstrap 字段 | Protobuf 类型 | 含义 |
|---|---|---|
| minimum_capacity | uint64 | 已承诺的最小 guest 窗口容量 |
| stub_start / stub_end | uint64 | stub 逻辑地址范围 |
| context_queue / context_region / spinning_queue | uint64 | 原 systrap 共享区地址 |
| sysmsg_stack / per_thread_memory | uint64 | 线程栈起点与每线程跨度 |
| shared_stack_offset / message_offset | uint64 | 原线程共享栈与消息的文件偏移 |
| syscall_file_offset / syscall_stub_address | uint64 | 原 syscall 共享页的文件偏移与逻辑地址 |
| memory_file_id | int32 | Sentry 的引导 MemoryFile FD 数字，作为源关联键 |
| memory_descriptor_id | uint64 | 本次引导资源编号 |
| deep_sleep_ticks | uint64 | 原 systrap 深睡阈值 |
| maximum_threads | uint32 | 原生线程总数，包含 syscall 线程 |
| hwcap1 / hwcap2 | uint64 | 既有宿主指令能力位 |
| thread_priority | int32 | 原生执行线程的宿主 nice：沿用上游 systrap 初始化线程 nice+1 的规则，执行端在线程出生时设置；guest 的 nice 由虚拟内核维护 |

| ExecutorReady 字段 | Protobuf 类型 | 含义 |
|---|---|---|
| capacity | uint64 | 原生窗口容量 |
| pid | int32 | Executor PID |
| syscall_tid | int32 | syscall 辅助线程 TID |

| 边界 | 输入 / 返回 |
|---|---|
| Go → Kotlin `SpawnAddressSpace` | `ExecutorBootstrap` PB bytes，memory/control/kill FD；返回原 AddressSpaceProxy |
| Binder `spawnAddressSpace / attach` | 仅包一层 Parcelable 的原 PB 对象；FD 保持 ParcelFileDescriptor |
| Kotlin → Rust `Executor` | `ExecutorBootstrap` PB bytes，按 memory/control/kill 顺序交付的 FD 列表、trusted UID 与 Context.dataDir 字符串 |
| Rust → Kotlin `ready` | `ExecutorReady` PB bytes，Kotlin 解析为原 PB 类型 |
| Kotlin → Go `AddressSpaceProxy.Ready` | 同一 `ExecutorReady` PB bytes |

gomobile 与 UniFFI 的 bytes 是生成消息的传输编码，业务层仍访问明确字段。Kotlin Parcelable 只包装生成消息，不重复声明字段；其序列化沿用 MountDelivery 已使用的 PB Serializable 支持。Go 与 Rust 内部直接使用生成类型，不反复编解码。

dataDir 只来自 Kotlin 的 Context，由执行端拼出缓存路径，不进入 Go 构造的 PB。缓存身份由源码与编译条件决定，不进入 Worker 出生参数。

信号 pipe 的创建、绑定、移交和回收见[执行端信号](executor-signals.md)。

PB 仅在实例引导和就绪交接时使用，不进入 mmap、sysmsg 或执行热路径。Rust 先接管全部 FD，再解码和验证；解码失败、重复 attach、无效布局均关闭本次传入 FD。就绪消息解析失败则终止已创建实例并等待原 Binder 死亡；未取得原实例回执时的引导分配遵循[最终退役的失败语义](../workers/executor-pool.md#最终退役)。Binder 代理身份、FD 所有权和现有容量承诺保持原规则。

## 实现位置

| 文件 | 职责 |
|---|---|
| `proto/src/main/proto/rosetta/hosted/executor.proto` | 唯一 schema;Go 生成物在 `core/api/rosetta/hosted`,JVM 由 `:proto` 生成,Rust 由执行端的 `build.rs` 经 prost-build 生成到 Cargo OUT_DIR |
| `core/pkg/sentry/platform/systrap/stubhost_arm64.go` | 构造 `ExecutorBootstrap` |
| `core/pkg/hosted/host/host.go` | 经 `SentryHostProxy.SpawnAddressSpace` 交付,解析 `ExecutorReady` 并核对容量 |
| `workers/.../SentryHostBinderAdapter.kt`、`SupervisorCoordinator.kt`、`ExecutorRole.kt` | 只包装/转交原 PB 对象;容量承诺由 Supervisor 用生成 builder 设置 |
| `workers/.../parcel/ExecutorBootstrap.kt`、`ExecutorReady.kt` | 包装生成消息的 Parcelable,不重复声明字段 |
| `shim/src/bootstrap.rs`（a64shim 为 `src/runtime/bootstrap.rs`） | 布局校验;UniFFI 边界编解码,内部使用生成类型 |

## 同类结构的取舍

| 结构 | 处理 |
|---|---|
| 引导配置与就绪结果 | 各只有一份生成类型 ExecutorBootstrap / ExecutorReady;Parcelable 只做包装 |
| MountBatchMetadata / LocalMountDelivery / ExecutorUsage / ExecRequest | 已使用单源 PB，保持现有边界 |
| StateSnapshot / SentryState / ContainerInfo | 分别是 Go 内核运行状态、Binder 管理状态和持久化展示状态；现有代码执行状态语义转换，并非相同消息的镜像，不混为一份 |
| systrap 共享结构、LISAFS、FilesUpdated 参数 | 保持原协议与类型化参数，不改为 PB 字节容器 |
| WorkerLaunch 与角色参数 | Kotlin 管理模型；数据库继续 JSON，不因本次引导消息调整持久化 |
