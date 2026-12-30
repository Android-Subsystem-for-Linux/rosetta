# Binder RPC 协议与共享内存字节流

[文档目录](../../README.md) · [原生绑定](native-bindings.md) · [Executor 通道](executor-channel.md) · [进程树架构](../process/architecture.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/binder/` · `framework/foundation/kotlin/` · `framework/container/kotlin/` · `contracts/parcel/`

**在本项目中，Binder 只承载低频的管理、引导和控制面通信——包括 Employee 进程树管理、容器内核控制、executor 引导与映射控制、显示/外设/推理控制以及 DevTools 接入。** Kotlin 之间的跨进程接口全部由 `framework/binder/` 的 `@BinderService` 声明，再由 KSP2 编译期生成强类型 `Proxy` 与 `Stub`；Go 与 Rust 之间的控制面则走单源 `IExecutor.aidl` NDK Binder。至于高频的客体执行热路径，走的是 `platform/asl` 共享内存协议区；线程中断走[信号 pipe](executor-channel.md#执行端信号-pipe)；持久缓存和实时数据流走各自专用的原生通道。

```mermaid
flowchart TB
    UI["App UI · 测试"] --> Sup["Supervisor（:supervisor）"]
    CLI["宿主机 devtools runsc · display"] -->|"content read /attach + h2c gRPC"| Prov["DevToolsProvider（:supervisor）"]
    Prov --> Sup
    Sup --> Tree["EmployeeTree"]
    Tree -.->|"每实例独立身份"| H["EmployeeHost：子进程 · 单例 · FGS 租约"]
    Tree --> E["EmployeeControl：connect · attachHost · trim · stop"]
    E --> C["EmployeeConnection（出生描述 + Employee Endpoint）"]
    subgraph Endpoints["各 Employee 专属 Endpoint（纯 Unix 套接字服务继承空令牌 Binder）"]
        CoreEP["核心控制面：SentryControl · IExecutor(NDK) · EngineControl"]
        ExtEP["扩展控制面：GraphicsControl · BluetoothControl · InferenceControl"]
    end
    C --> CoreEP & ExtEP
    Prov -->|"SentryControl"| CoreEP
    UI --> CoreEP & ExtEP
```

---

## 控制面接口清单

| 接口 | 调用方向 | 传输模式与职责摘要 |
|---|---|---|
| `Supervisor` | App / Provider / 测试 -> Supervisor | 全 `suspend` 异步：`spawn`、`find`、`listEmployees`、`stopEmployee` |
| `EmployeeHost` | Employee -> Supervisor | 全 `suspend` 异步：`spawn`、`ensureSingleton`、`peekSingleton`、`stop`、`exited`、`acquireForegroundService`、`releaseForegroundService` |
| `EmployeeControl` | Supervisor -> `EmployeeService` | `suspend`：`connect`、`attachHost`、`children`、`trim`；`@Oneway` 单向异步：`stop(expectedId)` |
| `SentryControl` | Engine / DevTools / App -> `SentryService` | `suspend`：容器与子容器生命周期、cgroup、网络、文件归档与 `exec`；同步调用：状态/能力查询、发信号、trace 与非阻塞建立 `SharedReadableChannel`（详见[原生绑定](native-bindings.md#入口与-employee-方法契约)） |
| `SentryListener` / `ExecSessionControl` / `ExecSessionListener` | `SentryService` <-> 调用方 | 同步发信号或注册监听，通过 `@Oneway onExit(code)` 异步回调退出码 |
| `EngineControl` | App / 测试 -> `EngineService` | 全 `suspend` 异步：`socketPath`、`readConfig`、`updateConfig`、`probeRegistry`（见[容器引擎](../engine/overview.md)） |
| `IExecutor`（NDK Binder） | Sentry（Go）-> Executor（Rust） | 由单源 `.aidl` 生成 C++ 绑定：承载 `attach`、`createThread`、`filesUpdated` 以及 `oneway` 名称与优先级同步（详见 [Executor 通道](executor-channel.md#引导消息与就绪握手)） |
| `GraphicsControl` / `GraphicsSessionListener` | App / 测试 <-> `GraphicsService` | `suspend` 管 Surface 与剪贴板，同步查状态和取输入通道，`@Oneway` 推视口与输入法（IME）事件（见[图形架构](../graphics/architecture.md)） |
| `BluetoothControl` | 权限回调 -> `BluetoothService` | `suspend`：`refreshAdapter()`（见[虚拟蓝牙](../devices/bluetooth.md)） |
| `InferenceControl` | Sentry / Engine / 测试 -> `InferenceService` | 全 `suspend` 异步：`bindContainer`、`unbindContainer`（见[加速推理](../inference/overview.md)） |
| `DisplayExtension` | `DevToolsProvider` -> 主进程 `MainFragment` | `suspend`：`open`、`close`，通过 `BinderDiscovery` 广播动态发现（见[跨进程端点发现](../devtools/protocol.md#跨进程端点发现binderdiscovery)） |

`EmployeeControl` 只承载进程层的公共动作，不接受类型字符串或通用命令。纯 Unix 套接字服务（`AudioService`、`CameraService`、`CodecService`、`TpmService`）直接继承 `EmployeeService` 默认的空令牌 `Binder()`；其余服务则由调用方通过 KSP2 生成的 `<Interface>Binder.asClient(binder)` 获取强类型代理。

---

## 协程异步 Binder RPC（`framework/binder`）

`framework/binder/{annotations,ksp,runtime}`（包 `com.github.asl.binder`）是独立于进程框架的通用 Kotlin 协程 Binder RPC 框架，让跨进程 Binder 调用天然支持协程挂起与取消：

- **声明即契约**：在标准 Kotlin `interface` 上标注 `@BinderService` 即可——`suspend fun` 生成双端非阻塞异步 RPC，`@Oneway fun` 生成单向异步调用，普通 `fun` 保持同步短调用。原生支持基础类型、`String`、`ByteArray`、`IBinder`、`Parcelable`（含 `@Parcelize`、多态与可空）、`List<T>`、`Array<T>` 及嵌套 `@BinderService`。
- **KSP2 编译期生成**：`BinderServiceProcessor` 在同包下生成 `<Name>Binder`，提供 `asClient(binder)` 和 `asBinder(impl, scope)`（纯同步/单向服务额外提供不带 `scope` 的 `asBinder(impl)`，以及固定句柄身份的 `bind(impl)`）。即使同进程调用，`asClient` 也一律走完整的 `Parcel` 编解码，保证同进程与跨进程在 FD、`Surface` 等句柄所有权上语义完全一致。
- **O(1) 进程级多路复用回包（`BinderReplyRouter`）**：每个客户端进程全局只注册唯一 1 个 `BinderReplyRouter` `Binder` 节点，按单调 `callId` 分发所有在途 `suspend` 回包，并按目标服务去重挂载 `IBinder.linkToDeath`。服务端对每个客户端进程只需维持 O(1) 个 `BinderProxy`，每次 `suspend` RPC 仅执行 2 次单向 `transact`，全程不阻塞 Binder 线程。

```mermaid
sequenceDiagram
    participant C as 调用方协程
    participant R as BinderReplyRouter · 客户端单例
    participant S as 服务端 BinderRpcStub
    C->>R: suspendCancellableCoroutine 分配 callId 并去重挂接 DeathRecipient
    C->>S: FLAG_ONEWAY(txCode, callId, router, args)
    S->>S: CoroutineStart.LAZY 启动协程并按 callerPid 与 callId 登记
    alt 正常完成或业务异常
        S-->>R: FLAG_ONEWAY TX_REPLY(callId, STATUS, payload · WRITE_RETURN_VALUE)
        R-->>C: onTransact 内同步解包并 resumeWith(Result)
    else 调用方协程取消
        C->>R: invokeOnCancellation
        R-->>S: FLAG_ONEWAY TX_CANCEL(callId · 同目标 FIFO 保序)
        S->>S: job.cancel() 穿透至 Room · ServiceBinding · gobind
    else 客户端或服务端进程崩溃
        S--xR: DeathRecipient 触发
        R-->>C: 在途调用立即以 DeadObjectException 唤醒或服务端取消 job
    end
```

### 所有权、异常与回调边界

| 机制 | 契约 |
|---|---|
| FD 移交与取消后兜底关闭 | 服务端写回结果时传入 `PARCELABLE_WRITE_RETURN_VALUE`，写出后自动关闭发送端句柄；客户端在 `onTransact` 返回前同步反序列化，确保拿到时句柄有效。KSP2 编译期要求携带 `ParcelFileDescriptor` 的 `suspend` 返回类型实现 `Closeable`，保证调用取消后也能自动关闭迟到回包中的 FD |
| 标准异常映射 | `BinderRpc` 原生编解码 6 类运行时异常：`IllegalArgumentException`、`IllegalStateException`、`SecurityException`、`UnsupportedOperationException`（含缺包子类 `FeatureNotInstalledException`）、`NullPointerException` 与 `BadParcelableException`；其余异常统一映射为 `IllegalStateException` |
| 回调注册表 | `BinderCallbackRegistry<T>` 按底层 `IBinder` 索引，并在远端进程死亡时自动摘除；需要配对调用 `register` / `unregister` 的监听器，通过 `<Listener>Binder.bind(impl)` 固定单个 `Stub` 实例的身份 |
| Protobuf 载荷直传 | 跨 Binder 的 Protobuf 载荷（唯一 schema 在 `contracts/proto/`）在 `SentryControl` 与 `IExecutor` 上统一按原始 `ByteArray` 直传，不再手写镜像 `Parcelable`。Kotlin 层透传 Go ↔ Go 载荷时零次编解码（根容器的 `SentryArguments.rootfs` 经 `RootfsParceler` 传递并做 Base64 持久化） |

---

## 去中心化跨进程服务发现（`framework/binder/discovery`）

`framework/binder/discovery`（包 `com.github.asl.binder.discovery`）提供同 UID 下的动态 `@BinderService` 端点发现——不需要 Manifest 组件、不需要中心 Broker，也不依赖 Hilt。公开入口 `BinderDiscovery.instance` 暴露 `publish`、`await` 和 `invoke`，直接消费 KSP2 生成的 `BinderServiceDescriptor<T>`。

```mermaid
sequenceDiagram
    participant Sub as 消费端 BinderDiscovery
    participant AMS as Android BroadcastQueue
    participant Pub as 发布端 QueuedWork.handler
    participant IO as 发布端 Dispatchers.IO
    Sub->>AMS: 合并并发查询 sendOrderedBroadcast(ACTION_QUERY + DiscoverySnapshotSink)
    AMS->>Pub: 投递 QUERY（RECEIVER_NOT_EXPORTED）
    Pub->>Pub: 短锁拍本地快照 + goAsync()
    Pub->>IO: 异步投递快照
    IO->>Sub: 同步调用 DiscoverySnapshotSink.deliver(snapshot)
    IO->>AMS: pending.finish()
    AMS-->>Sub: 全部健康发布端完成后回调 resultReceiver（2 s 安全栅栏）
```

| 设计属性 | 契约 |
|---|---|
| 发布/订阅端分离懒注册 | 首次 `publish` 才注册 `QUERY` 接收器，首次 `await` / `invoke` 才注册 `PUBLISHED` / `UNPUBLISHED` 接收器，均使用 `RECEIVER_NOT_EXPORTED` 和 `QueuedWork.handler`；未参与发现的 `:employee*` 进程零注册、零唤醒 |
| 负载隔离 | 广播携带显式 `package`、`FLAG_RECEIVER_FOREGROUND` 和嵌套 `Bundle`（纯原语 + `Bundle.putBinder`），不传自定义 `Parcelable`，彻底避开 Split `ClassLoader` 冲突风险 |
| 无阻塞因果栅栏 | 发布端拍完快照后经 `goAsync()` 切到 `Dispatchers.IO` 回送，不阻塞 `QueuedWork.handler`。当 `timeout > 0` 时，消费端非阻塞触发并合并并发查询，等待 `revision` 唤醒，并配 2 s 安全定时器兜底，防止冻结的进程拖死整个查询 |
| 一致性与防复活 | 发布端串行更新本地表与发广播以保证 FIFO；消费端按 `(pid, epoch)` 和单调序号维护升序桶，并用“在途墓碑（tombstone）”防止旧消息乱序导致已下线端点复活。发起调用前校验 `binder.interfaceDescriptor`，远端条目挂载 `DeathHandle` 在进程死亡时自动剔除 |

**Android 14+ Cached App Freezer 边界**：如果发布端进程退到后台已被系统冻结，而消费端此时才首次冷启动发 `QUERY`，广播会被系统延迟直到解冻，并触发 2 s 栅栏超时。需要在后台常驻响应的服务，应当实现为 `EmployeeService` 交由 `SupervisorService` 托管。

---

## 共享内存字节通道（`SharedReadableChannel` / `SharedWritableChannel`）

`SharedReadableChannel` 和 `SharedWritableChannel`（`com.github.asl.foundation.io`）是基于 `libasl.foundation.jni.so`（不引入 Tokio）的标准 NIO 可中断零拷贝读写通道，主要用于 `SentryControl` 的文件读取、堆栈/profile 导出、指标和 seccheck 流式输出；也可通过 `SharedByteChannels.openPair()` 创建一对对称的读写通道。

```mermaid
flowchart TB
    S["Sentry Go · Rust 生产者（8 x 16 KiB 环形槽）"] -->|"逐槽写入"| M["共享 memfd"]
    S <-->|"SOCK_SEQPACKET：ready_bytes · consumed · finished"| C["Unix 控制 socket"]
    M -->|"UniFFI 零拷贝直填 DirectByteBuffer"| R["SharedReadableChannel（InterruptibleChannel + Parcelable）"]
    C <--> R
    R --> UI["App UI 消费端"]
    R --> D["DevToolsProvider（:supervisor）"] -->|"h2c gRPC stdout 帧"| CLI["宿主机 devtools runsc"]
```

| 特性 | 契约 |
|---|---|
| NIO 零拷贝 | 实现标准 `ReadableByteChannel` / `WritableByteChannel` 与 `InterruptibleChannel`（写端额外提供 `finish(error)`）。传 `DirectByteBuffer` 时一步完成零拷贝读写，传普通堆缓冲时自动复用直接缓冲；同库的 `UnixSocket` 共用这套底座 |
| `Parcelable` 交接 | 跨进程只序列化最轻量的协议游标和 2 个 FD（`memory`、`control`），不传原生指针或 Binder 代理。建链与反序列化均为懒挂载，不立即加载 `.so` 或执行 `mmap`；无论在读写前还是传输中途都支持无损转交（`PARCELABLE_WRITE_RETURN_VALUE` 同步解映射释放本端，`flags = 0` 只复制 FD） |
| 控制帧协议 | Go 与 Rust 双端经 `AF_UNIX` `SOCK_SEQPACKET` 收发 `contracts/proto/asl/hosted/stream.proto` 原子帧：生产者写完发 `ready_bytes` 告知有效长度 → 消费端读完回 `consumed` 归还槽位 → 末尾发 `finished`（空串表示正常 EOF，非空表示错误） |
| 取消与容器连接 | Rust 侧用本地 `eventfd` 配合 `poll` 等待；调用 `close()` 或 `runInterruptible` 中断时立刻唤醒并确定性解映射与关闭 FD，对端感知断连后即取消生产（触发 checkpoint 或关闭容器会先中止在途读取）。`SentryControl.connect(network, address)` 另外交付 Unix socket `ParcelFileDescriptor`（`tcp` 支持 `SHUT_WR` 半关闭，`udp` 为 `SOCK_SEQPACKET`，见[容器网络](../kernel/network.md#连接与转发)） |

---

## 核心 Parcelable 契约

| 类型 | 关键字段与用途 |
|---|---|
| `EmployeeId` / `EmployeeType` | 唯一进程出生 ID / 稳定服务类型标识（不依赖混淆类名） |
| `EmployeeRequest` / `EmployeeLaunch` | 服务类型 `type` 与不可变值参数 `arguments`；`EmployeeRequest` 附可选全局唯一 `name`，`EmployeeLaunch` 附已分配的 `EmployeeId` |
| `EmployeeDescription` / `EmployeeConnection` / `EmployeeRef` | 出生描述（`launch`、`instanceToken`、`pid`/`uid`）、连接结果（`description` + `endpoint`）、可传递引用（`launch`、`component`、`instanceToken`、`binder`） |
| `SpawnedEmployee` / `NamedEmployee` / `EmployeeInfo` | 创建返回（`EmployeeRef` + `endpoint`）、按名查询结果（已死时 `endpoint` 为空）、进程树状态快照（含 `type`、`state`、`exitCode`） |
| 各服务出生参数 | 不可变 `Parcelable` 参数，完整清单见[服务清单与参数边界](../process/architecture.md#服务清单与参数边界) |
| 服务状态与 PB 载荷 | `SentryState`（状态、`exitCode`、`pid`）、`DisplayState`（KMS 活跃、首帧、剪贴板、IME 遮挡）；复合消息统一以 `contracts/proto/` 原始字节透传 |

`EmployeeService` 子类本身就是 Android `Service`，需要目录路径（如 Sentry `dataDir`、Executor `codeCacheDir`）时直接从 `Context` 读取，不通过 `EmployeeLaunch` 或引导 PB 传递；FD、Binder 与原生堆指针都不会写进启动快照或数据库。
