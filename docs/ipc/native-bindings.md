# Kotlin ↔ Go 参数边界

[文档目录](../README.md) · [Binder](binder.md) · [Protobuf 生成](../development/protobuf.md)

**普通调用直接传明确类型；集合与跨 Go/Kotlin/Rust 的结构使用同源 Protobuf。OCI 输入、数据库参数持久化继续使用 JSON。**

```mermaid
flowchart TB
    Call[跨 Kotlin / Go 边界] --> Scalar[标量 / 固定小对象]
    Scalar --> Direct[gomobile 明确参数 / 快照对象]
    Call --> Batch[argv / 挂载批次 / executor 使用快照<br/>跨三语言的引导与就绪结构]
    Batch --> PB[顶层 proto 单一源<br/>一次 ByteArray 批量交付]
    Call --> Domain[OCI 输入 / DB 参数持久化]
    Domain --> JSON[原 JSON 字符串 / kotlinx.serialization]
```

锁定的 gomobile 支持标量、`[]byte`、已绑定包中的命名对象指针和接口；不支持 `[]string`、结构切片、整数切片或 map。对象字段逐个 getter 会跨 JNI；集合不采用 `Len/Get` 逐项取值。PB 生成类型不直接暴露给 gobind。

## 直接类型化的方法

### SentryBoot

| 参数 | Go 类型 / Kotlin 类型 | 含义 |
|---|---|---|
| containerID | string / String | 容器生命周期身份；不作为文件属性的分区键 |
| dataDir | string / String | Role 从 Context 取得的 App 数据目录；FileBackend 自行定位 l2s 与共享 DB |
| specJSON | string / String | 原始 OCI 配置；保留 JSON |
| session | proxy.SentryHostProxy / 生成接口 | 本容器宿主回调对象 |
| 返回结果 | *sentry.Sentry，error / 生成对象，异常 | 已创建的 Go 角色对象 |

一次调用传入以上参数，不再包一层 JSON 或 PB。

目录契约见[文件系统架构](../storage/filesystem/architecture.md)。GoferBoot 为 `GoferBoot(dataDir string) → (*gofer.Gofer, error)`；GoferRole 从 Context 取得目录，不接收文件属性分区身份。不引入跨语言 FileBackend 配置副本。

### Sentry.State

无参数，返回 `*StateSnapshot, error`。快照只暴露读取方法，不提供 setter；以下字段保持现有含义。

| 读取方法 | Go 类型 / Kotlin 类型 | 含义 |
|---|---|---|
| Status() | int64 / Long | `hostedpb.ContainerStatus` 枚举的数值(CREATED、RUNNING、PAUSED、STOPPED);Kotlin 用生成的 `ContainerStatus.forNumber` 映射为 ContainerInfo 状态 |
| ExitCode() | int64 / Long | guest 退出码 |
| ContainerID() | string / String | 固定容器身份 |
| LogicalCapacity() | int64 / Long | 非负 guest 窗口容量 |

一次 State 生成独立快照；status/exitCode 在同一锁内取得，容量沿用现有宿主查询。Kotlin 的固定数量读取只读此快照，不重新读取实时状态；随后构造现有 SentryState，AIDL 不变。

[Executor 引导消息](executor-bootstrap.md)由顶层 proto 同时生成 Go/JVM/Rust 类型；FFI 传 PB bytes，Binder 直接包装原 PB 对象，没有手写的字段镜像，就绪结果一次交接。只有初始化使用 PB，原 systrap 与映射热路径不变。

## 批量方法

唯一源文件为顶层 proto 模块的 `proto/src/main/proto/rosetta/hosted/bindings.proto`。生成的 Go/JVM 类型定义字段，业务不再另写 JSON 键或镜像 DTO。

| 方法 | 参数 | 返回结果 | 调用方向 |
|---|---|---|---|
| Sentry.Exec | request：`[]byte`，编码 ExecRequest；stdinFD/stdoutFD/stderrFD：各 int64 | *ExecSession，error | sentry Kotlin → Go |
| Sentry.ExecutorUsage | 无 | `[]byte`，编码 ExecutorUsageSnapshot；error | sentry Kotlin → Go |
| GoferProxy.AttachMounts | request：`[]byte`，编码 MountBatchRequest | `[]byte`，编码 LocalMountDelivery；error | sentry Go → Kotlin 回调 |
| Gofer.AttachMounts | request：`[]byte`，编码 MountBatchRequest | `[]byte`，编码 LocalMountDelivery；error | gofer Kotlin → Go |

`[]byte` 在 Kotlin 对应 ByteArray，不保证零拷贝。参数仅在同步调用期间借用，Go 如需跨调用保留必须复制。PB 解析/编码失败通过现有 error → 异常通路传播，不返回假成功或忽略编码错误。

### Exec 与使用快照字段

| 消息 | 字段 | Protobuf 类型 | 含义 |
|---|---|---|---|
| ExecRequest | argv | repeated string | 已有 exec 参数列表，顺序不变 |
| ExecutorUsageSnapshot | executors | repeated ExecutorUsageEntry | 一次管理快照；空列表合法 |
| ExecutorUsageEntry | worker_id | string | 既有 executor WorkerId |
| ExecutorUsageEntry | phase | ExecutorPhase enum | ACTIVE、CLEANING、IDLE、RETIRING；UNSPECIFIED/未知值报错 |

Exec 的 root 用户、`PATH=/bin` 和 cwd `/` 在 Go 中直接构造为现有 OCI Process，不把 argv 临时包装成 OCI JSON，不扩大 exec 的可配置字段。外层 `ISentry.exec(String[], PFD[])` 不变。使用快照只在角色边界转换，systrap 内部 map 与状态机不变，不增加借出/归还的 RPC 或 SQL。

### 挂载字段与 Binder 交付

| 消息 | 字段 | Protobuf 类型 | 含义 |
|---|---|---|---|
| MountBatchRequest | sources | repeated MountSource | 按既有根与 OCI bind 源的顺序，一次交付 |
| MountSource | path | string | 宿主源绝对路径 |
| MountSource | read_only | bool | 既有只读配置 |
| MountSource | host_uds | string | 既有宿主 Unix socket 策略 |
| MountSource | host_fifo | string | 既有宿主 FIFO 策略 |
| MountBatchMetadata | mounts | repeated MountMetadata | 与 sources 和 FD 列表按位置一一对应 |
| MountMetadata | is_file | bool | 既有 GoferMount.IsFile |
| LocalMountDelivery | local_fd，字段 1 | repeated int32，非 packed | 当前进程内的 FD 数字；发送时先写完整列表，仅用于该进程 Kotlin ↔ Go 交接 |
| LocalMountDelivery | metadata，字段 2 | MountBatchMetadata | 直接嵌套原 PB 子消息；Go/Kotlin/Binder 都使用同源生成类型 |

```mermaid
sequenceDiagram
    participant SG as Sentry Go
    participant SK as Sentry Kotlin
    participant GK as Gofer Kotlin
    participant GG as Gofer Go
    SG->>SK: MountBatchRequest bytes
    SK->>GK: Binder attachMounts(request bytes)
    GK->>GG: 同一 request bytes
    GG->>GG: 解请求，批量建立原 LISAFS 文件源
    GG-->>GK: LocalMountDelivery bytes
    GK->>GK: 一次解析 LocalMountDelivery，adopt 本进程 FD
    GK-->>SK: Binder：MountBatchMetadata 对象 + PFD[]
    SK->>SK: 直接设置 metadata 对象、detach FD、编码 LocalMountDelivery
    SK-->>SG: LocalMountDelivery bytes
    SG->>SG: 解 metadata，交给原挂载调用者
```

这里 envelope 指 LocalMountDelivery 这个进程内传输消息，不是新增 RPC。只有最外层 LocalMountDelivery 在 gomobile 边界编码为 bytes；metadata 直接使用 MountBatchMetadata 子消息，没有单独的内层编解码或镜像 DTO。挂载批次两侧各一次 FFI，调用数不随挂载数量增长。

**IGofer 的目标签名为 `attachMounts(in byte[] request) → MountDelivery`。** MountDelivery 承载 `metadata: MountBatchMetadata` 和 `descriptors: Array<ParcelFileDescriptor>`；原 PB 类型实现 java.io.Serializable，由 Parcelize 原生支持。workers 以 api 暴露现有 proto 依赖，使调用方可读取公开字段类型。Binder 真实传递 FD，不传 LocalMountDelivery 或原进程 FD 数字。

保留 1…256 个源的限制、原序交付与失败回收。源数、metadata 数和 FD 数必须一致，FD 非负且不重复；FD 0 合法，缺项通过数量检查识别。Go/JVM 生成器将完整 FD 列表写在 metadata 之前；子消息解析失败时，双方从已解出的 FD 列表执行现有回收。adopt/detach 失败同样回收已接管的全部 FD，重复 FD 只关闭一次。成功后所有权交给原挂载调用者；Binder 返回值仍在完成 parcel 写入后关闭发送端 PFD。LISAFS wire 不变。

local_fd 使用非 packed 编码，后续字段截断时仍可回收已完整解出的 FD；不承诺从任意损坏字节恢复无法解析的句柄，也不增加手写 PB 解析器。

## JSON 保留边界

| 场景 | 目标 |
|---|---|
| config.json / ContainerParams.specJson / SentryRole.Arguments.specJson | OCI 配置输入，原始 JSON 字符串到 Go 解析 |
| RoleFactory KSerializer / WorkerStore.arguments_json / 容器 spec_json | 数据库参数持久化，继续 kotlinx.serialization JSON；不改变 Room schema |
| runsc workers 的 stdout | CLI 展示文本，原样经 gRPC bytes 输出 |

不把第三方 gVisor 的 OCI、日志或内部实现 JSON 纳入批量替换；不因检索到 serde_json 依赖而修改 Rust。

默认测试 rootfs 的位置由 Kotlin 的 `GoferRole.defaultRootfs` 定义,App 的 `RootfsManager.location` 只提供布局。现有 Gofer 首次 attachMounts 涉及该位置时,先从原 APK asset 读取 BusyBox,再调用 `PrepareRootfs(dataDir, rootDir, busyboxBytes)`;实际挂载源解析随后进行。Go 绑定仍封装在 workers,App 的模块依赖不变,不增加进程或元数据 RPC。目录与文件准备使用同源 FileBackend,完整内容替换沿用出生/发布恢复协议。
