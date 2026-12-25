# Binder RPC 协议与共享内存字节流

[文档目录](../../README.md) · [原生绑定](native-bindings.md) · [Executor 通道](executor-channel.md) · [进程树架构](../process/architecture.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/binder/` · `framework/foundation/kotlin/` · `framework/container/kotlin/` · `contracts/parcel/`

**Binder 只承载低频的管理、引导与控制面，包括 Employee 进程树、容器内核控制、executor 引导与映射控制、显示/媒体/外设/推理宿主接口以及 DevTools 接入。** Kotlin ↔ Kotlin 跨进程接口全部由 `framework/binder/` 的 `@BinderService` 声明与 KSP2 生成的强类型 `Proxy`/`Stub` 承载；Go ↔ Rust 控制面使用单源 `IExecutor.aidl` / `ExecutorAttachResult.aidl` NDK Binder。guest 执行走 `platform/asl` 共享协议区，中断走[信号 pipe](executor-channel.md#执行端信号-pipe)，持久缓存由执行端直读写，Docker API、蓝牙/USB 与音视频/推理数据走各自原生通道。

---

## 接口与调用方向

```mermaid
flowchart TB
    UI["App UI / 测试"] --> Boss["Boss<br/>（:boss 进程）"]
    CLI["宿主机 devtools runsc / display"] -->|"content read /attach<br/>+ adb reverse gRPC"| Prov["DevToolsProvider<br/>（:boss 进程）"]
    Prov --> Boss
    Boss --> Tree["EmployeeTree"]
    Tree -.->|"每 Employee 独立身份"| H["EmployeeHost<br/>子进程 · 单例唤醒 · 动态 FGS"]
    Tree --> E["EmployeeControl<br/>connect · attachHost · trim · stop"]
    E --> C["EmployeeConnection<br/>出生描述 + 角色专属 Binder"]
    subgraph Endpoints["角色专属接口"]
        CoreEP["核心执行与引擎接口<br/>SentryControl · IExecutor(NDK) · EngineControl"]
        MediaEP["图形与媒体接口<br/>GraphicsControl · AudioControl · CodecControl · CameraControl"]
        DevEP["外设与推理接口<br/>BluetoothControl · UsbControl · TpmControl · InferenceControl"]
    end
    C --> CoreEP & MediaEP & DevEP
    Prov -->|"SentryControl"| CoreEP
    UI --> CoreEP & MediaEP & DevEP
```

| 接口 | 调用方向 | 传输模式与核心方法 |
|---|---|---|
| `Boss` | App / Provider / 测试 → Boss | 全 `suspend`：`spawn(EmployeeRequest)` → `SpawnedEmployee`、`find(name)` → `NamedEmployee?`、`listEmployees()` → `List<EmployeeInfo>`、`stopEmployee(EmployeeId)` |
| `EmployeeHost` | Employee → Boss | 全 `suspend`：`spawn(EmployeeRequest)`、`ensureSingleton(RoleKey)`、`peekSingleton(RoleKey)`、`stop(child)`、`exited(code)`、`acquireForegroundService(token, typeMask)`、`releaseForegroundService(token)` |
| `EmployeeControl` | Boss → `EmployeeService` | `suspend`：`connect()`、`attachHost(EmployeeHost)`、`children()` → `List<EmployeeRef>`、`trim()`；`@Oneway`：`stop(expectedId)` 匹配出生 ID 后自终止 |
| `SentryControl` | 父进程 / DevTools → `SentryRole` | `suspend`：容器与子容器生命周期、进程/统计/cgroup 控制、网络转发、文件归档与 `exec`；同步：瞬时状态/能力查询、信号、trace 会话与非阻塞 `SharedReadableChannel` 建链（详见[原生绑定](native-bindings.md#入口与角色方法契约)） |
| `SentryListener` | `SentryRole` → 订阅者 | `@Oneway onExit(code)`；订阅时已退出则立即通知 |
| `ExecSessionControl` / `ExecSessionListener` | 引擎 / DevTools ↔ `SentryRole` | 同步：`signal`、`signalForeground`、`addListener(ExecSessionListener)`；回调 `@Oneway onExit(code)` |
| `EngineControl` | App / 测试 → `EngineRole` | 全 `suspend`：`socketPath()`、`readConfig()`、`updateConfig(json)`（`SIGHUP` 热重载 `daemon.json`）、`probeRegistry(target)`（分步探测镜像源连通性 JSON） |
| `IExecutor`（NDK Binder） | Sentry Go → Executor Rust | 单源 `IExecutor.aidl` / `ExecutorAttachResult.aidl` 经 `aidl --lang=ndk --min_sdk_version=29` 生成 C++ 绑定：承载 `attach`、`createThread`、`filesUpdated` 以及 `oneway setProcessName` / `setProcessPriority`，详见 [Executor 通道](executor-channel.md#引导消息与就绪握手) |
| `GraphicsControl` / `GraphicsSessionListener` | App / 测试 ↔ `GraphicsRole` | `suspend`：`attachSurface`、`detachSurface`、`setClipboard`；同步：`socketDirectory`、`state`、`openInputChannel`、`registerListener`/`unregisterListener`；`@Oneway`：缩放、显示指标、安全区、视口、`setImeOcclusion` 与回调事件 |
| `AudioControl` / `CodecControl` / `CameraControl` | App / Sentry / 测试 → 媒体角色 | 全 `suspend`：`socketPath()`（分别返回 `run/audio/pulse/native`、`run/codec/video`、`run/camera/camera`） |
| `BluetoothControl` | App / Sentry / 测试 → `BluetoothRole` | 全 `suspend`：`socketPath()`（`run/bluetooth/bt.sock`）、`refreshAdapter()`（授予权限后即时刷新适配器状态） |
| `UsbControl` | App / Sentry / 测试 → `UsbRole` | 全 `suspend`：`socketPath()`（`run/usb/usb.sock`） |
| `TpmControl` | Sentry / 测试 → `TpmRole` | 同步：`socketPath()`（返回 `<dataDir>/run/tpm/<hex16>/tpm`） |
| `InferenceControl` | Sentry / Engine / 测试 → `InferenceRole` | 全 `suspend`：`caps()`（能力摘要 JSON）、`bindContainer(containerId)`、`unbindContainer(containerId)` |
| `DisplayExtension` | `DevToolsProvider`（`:boss`）→ 主进程（`MainStage`） | `suspend`：`open(containerId, containerName)`、`close()`；经 `BinderDiscovery` 广播发现，见[去中心化跨进程服务发现](#去中心化跨进程服务发现frameworkbinderdiscovery)与[DevTools 端点发现](../devtools/protocol.md#跨进程端点发现binderdiscovery) |

`EmployeeControl` 只承载进程层公共动作，不接受 role 字符串或通用命令。`EmployeeConnection` 携带业务 `IBinder`：服务端由 `RoleFactory.asBinder` 暴露，调用方经 KSP 生成的 `<Interface>Binder.asClient` 获取代理。OCI root/bind 由 Sentry 内 decorfs 直接挂载；`DevToolsProvider` 接入与冷启动握手见[协议与启动握手](../devtools/protocol.md)。

---

## 协程异步 Binder RPC（`framework/binder`）

`framework/binder/{annotations,ksp,runtime}`（包 `com.github.asl.binder`）是独立于进程框架的通用 Kotlin 协程 Binder RPC 框架：

- **声明即契约**：服务接口以标准 Kotlin `interface` 声明并标注 `@BinderService`。`suspend fun` 表示双端非阻塞异步调用，`@Oneway fun` 表示单向异步，普通 `fun` 表示同步短调用。框架原生编解码基础类型、`String`、`ByteArray`、`IBinder`、`Parcelable`（含 `@Parcelize`、多态与可空）、`List<T>`、`Array<T>` 及嵌套 `@BinderService`。
- **KSP2 代码生成**：`BinderServiceProcessor` 在同包生成 `<Name>Binder` 对象，提供 `asClient(binder)` 与 `asBinder(impl, scope)`；纯同步或单向服务还提供 `asBinder(impl)` 与固定句柄身份的 `bind(impl)`。`asClient` 始终返回经过 `Parcel` 编解码的 `Proxy`，使同进程与跨进程调用保持一致的 FD/`Surface` 所有权语义。
- **进程级多路复用回包（`BinderReplyRouter`）**：每个客户端进程全局注册唯一 1 个 `BinderReplyRouter` `Binder` 节点，按单调 `callId` 路由所有在途 `suspend` RPC 回包，并按目标去重挂接 `IBinder.linkToDeath`。服务端对每个客户端进程只维持 **O(1)** 个 `BinderProxy`，每次 `suspend` RPC 仅执行 2 次单向 `transact`（请求与回包）。

```mermaid
sequenceDiagram
    participant C as 调用方协程
    participant R as BinderReplyRouter<br/>（客户端进程唯一单例 Binder）
    participant S as 服务端 BinderRpcStub (scope)
    C->>R: suspendCancellableCoroutine 分配 callId<br/>按目标去重挂接 DeathRecipient
    C->>S: FLAG_ONEWAY(txCode, callId, router, args)
    S->>S: CoroutineStart.LAZY 在 scope 启动协程<br/>按 (callerPid, callId) 登记，按 router 去重挂接 DeathRecipient
    alt 正常完成或业务异常
        S-->>R: FLAG_ONEWAY TX_REPLY(callId, STATUS_OK/ERROR, payload)<br/>（携带 PARCELABLE_WRITE_RETURN_VALUE）
        R-->>C: 在 onTransact 内同步解包并 resumeWith(Result)
    else 调用方协程取消
        C->>R: invokeOnCancellation
        R-->>S: FLAG_ONEWAY TX_CANCEL(callId)（同目标 FIFO 顺序送达）
        S->>S: job.cancel() 穿透至 Room / ServiceBinding / gobind
    else 客户端或服务端进程崩溃
        S--xR: DeathRecipient 触发
        R-->>C: 所有在途调用立即以 DeadObjectException 唤醒（或服务端取消在途 job）
    end
```

- **FD 自动移交与迟到关闭**：服务端写回结果时传入 `Parcelable.PARCELABLE_WRITE_RETURN_VALUE`，使返回的 `ParcelFileDescriptor` 与 `SharedReadableChannel`/`SharedWritableChannel` 在写出后自动关闭发送端句柄；客户端在 `onTransact` 返回前同步完成反序列化保证句柄有效。KSP 编译期要求携带 `ParcelFileDescriptor` 的 `suspend` 返回类型实现 `Closeable`，确保调用方已取消时自动关闭迟到回包中的 FD。
- **异常映射**：`BinderRpc` 统一编解码 6 类标准运行时异常：`IllegalArgumentException`、`IllegalStateException`、`SecurityException`、`UnsupportedOperationException`、`NullPointerException` 与 `BadParcelableException`。其中 `FeatureNotInstalledException` 作为 `UnsupportedOperationException` 子类，在缺失可选 Split APK 时跨进程透传消息；其余异常统一映射为 `IllegalStateException`，避免静默中止调用方协程树。
- **回调注册表（`BinderCallbackRegistry<T>`）**：按底层 `IBinder` 索引回调并在远端死亡时自动摘除；需要配对 `register`/`unregister` 的监听器通过 `<Listener>Binder.bind(impl)` 固定单个 `Stub` 实例身份。

---

## 去中心化跨进程服务发现（`framework/binder/discovery`）

`framework/binder/discovery`（包 `com.github.asl.binder.discovery`）作为独立子模块，提供零 Manifest 组件、无中心 Broker、零 Hilt 依赖的同 UID 动态 `@BinderService` 端点发现。公开入口 `BinderDiscovery.instance` 提供 `publish`、`await` 与 `invoke`，直接消费 KSP 生成的 `BinderServiceDescriptor<T>` 与 `kotlin.time.Duration` 超时。

```mermaid
sequenceDiagram
    participant Sub as 消费端（BinderDiscovery）
    participant AMS as Android BroadcastQueue
    participant Pub as 发布端（QueuedWork.handler）
    participant IO as 发布端（Dispatchers.IO）
    Sub->>AMS: 单飞 sendOrderedBroadcast(ACTION_QUERY + DiscoverySnapshotSink)
    AMS->>Pub: 投递 QUERY（RECEIVER_NOT_EXPORTED）
    Pub->>Pub: 短锁拍本地快照 + goAsync()
    Pub->>IO: 异步投递快照
    IO->>Sub: 同步 Binder 调用 DiscoverySnapshotSink.deliver(snapshot)
    IO->>AMS: pending.finish()
    AMS-->>Sub: 所有健康发布端完成后回调 resultReceiver（2 s 安全栅栏）
```

| 设计属性 | 契约 |
|---|---|
| 角色分离懒注册 | 首次 `publish` 注册 `QUERY` 接收器，首次 `await`/`invoke` 注册 `PUBLISHED`/`UNPUBLISHED` 接收器，均使用 `RECEIVER_NOT_EXPORTED` 与 `QueuedWork.handler`；未参与发现的 `:employee*` 进程零注册、零唤醒 |
| 负载隔离 | 所有广播携带显式 `package`、`FLAG_RECEIVER_FOREGROUND` 与嵌套 `Bundle`（纯原语 + `Bundle.putBinder`），零自定义 `Parcelable` 与 Split `ClassLoader` 风险 |
| 无阻塞因果栅栏 | 发布端拍快照后通过 `goAsync()` 切到 `Dispatchers.IO` 回调 `DiscoverySnapshotSink`，不阻塞 `QueuedWork.handler`；`timeout > 0` 路径非阻塞触发查询并直接等待 `revision` 唤醒，2 s 安全定时器兜底防冻结 peer 拖死 |
| 一致性与防复活 | 发布端串行本地表与出站广播保证 FIFO；消费端按 `(pid, epoch)` 与单调序号维持严格升序桶，配在途 tombstone 防止乱序快照复活已撤销端点；入桶仅核对线协议 descriptor，调用协程再验 `binder.interfaceDescriptor`，远端条目挂 `DeathHandle` 自动剔除 |

**Android 14+ Cached App Freezer 边界**：若发布端进程退后台已被冻结而消费端才首次冷启动发 `QUERY`，系统可能延迟投递上下文广播直至解冻并触发 2 s 栅栏超时。需要后台常驻响应的服务应作为 `Role` 经 `BossService` 托管。

---

## Protobuf 载荷直传

跨 Binder 的 Protobuf 载荷（唯一 schema 在 `contracts/proto/`）在 `SentryControl` 与 `IExecutor` 线协议上统一以原始 `ByteArray` 直传，不定义镜像 Parcelable：

- **Go ↔ Go 零解包直通**：`EngineContainerHost` 与 `SentryEndpoint` 在 `SentryControl` RPC 上透传原始 `ByteArray`。子容器 `Rootfs`、`ExecRequest`、`NetworkInterface`、`Route`、`ProcessList`、`ContainerStats`、`PathStat`、`ExtractOptions` 与 `FileOpResult` 在 Kotlin 层零次编解码；根容器出生参数 `SentryArguments.rootfs` 持有强类型 `Rootfs`，在 Parcel 中经 `RootfsParceler` 读写，在 `boss.db` JSON 中以 Base64 持久化。
- **查询与事件接口**：`SentryControl.cpuFeatures()` 与 `syscallCompatibility()` 在容器启动前即可查询；`createTrace`/`listTrace`/`traceMetadata`/`streamTrace`/`deleteTrace` 管理 seccheck 会话（关闭流不删除会话），详见 [DevTools CLI 概览](../devtools/overview.md#流式诊断指标trace-与-events)。

---

## 共享内存字节通道（`SharedReadableChannel` / `SharedWritableChannel`）

`SharedReadableChannel` 与 `SharedWritableChannel`（`com.github.asl.foundation.io`）是标准 NIO 可中断读写通道，由 `libasl.foundation.jni.so` 零拷贝底座驱动。它们用于 `SentryControl` 的文件读取、堆栈/profile 导出、指标与 seccheck 流式输出，也支持通过 `SharedByteChannels.openPair()` 创建对称读写对。

```mermaid
flowchart TB
    S["Sentry Go / Rust 生产者<br/>（8 × 16 KiB 环形槽）"] -->|"逐槽写入"| M["共享 memfd"]
    S <-->|"SOCK_SEQPACKET<br/>ready_bytes / consumed / finished"| C["Unix 控制 socket"]
    M -->|"UniFFI &mut [u8] 零拷贝直填 DirectByteBuffer"| R["SharedReadableChannel<br/>（AbstractInterruptibleChannel + Parcelable）"]
    C <--> R
    R --> UI["App UI 消费端"]
    R --> D["DevToolsProvider（:boss）"] -->|"h2c gRPC stdout 帧"| CLI["宿主机 devtools runsc"]
```

| 特性 | 契约 |
|---|---|
| NIO 外观与零拷贝 | 实现标准 `ReadableByteChannel`/`WritableByteChannel` 与 `InterruptibleChannel`（写端另提供 `finish(error)`）。`DirectByteBuffer` 一步零拷贝读写，堆缓冲与流适配自动复用直接缓冲；同库 `UnixSocket` 共用该零 Tokio 底座 |
| `Parcelable` 交接 | 仅序列化最小协议游标与 2 个 FD（`memory`、`control`），不传原生指针或 Binder 代理。建链与反序列化懒挂载，不立即加载 `.so` 或 `mmap`；支持读写前与中途无损转交（`PARCELABLE_WRITE_RETURN_VALUE` 同步解映射释放本端，`flags = 0` 仅复制 FD 且本端关闭不 `shutdown` 对端） |
| 控制帧协议 | Go 与 Rust 双端经 `AF_UNIX` `SOCK_SEQPACKET` 传递 `contracts/proto/asl/hosted/stream.proto` 原子帧：`ready_bytes` 发布槽位有效长度 → 消费端回 `consumed` 归还槽位（满环阻塞写、空环阻塞读）→ 末尾发送 `finished`（空串为正常 EOF，非空为错误） |
| 取消与隔离 | Rust 侧以本地 `eventfd` 协同 `poll` 阻塞等待；`close()` 或协程 `runInterruptible` 中断立即唤醒读写并确定性解映射与关闭 FD，对端感知断连即取消生产。读文件不持运行时控制锁，checkpoint 或容器关闭会先中止在途读取 |

### 容器连接

`SentryControl.connect(network, address)` 返回 Unix socket 的 `ParcelFileDescriptor`：`tcp` 支持 `shutdown(SHUT_WR)` 半关闭；`udp` 使用 `SOCK_SEQPACKET` 按报文收发。`redirect` 为反向转发，语义边界见[连接与转发](../kernel/network.md#连接与转发)。

---

## 核心 Parcelable 契约

| 类型 | 关键字段与用途 |
|---|---|
| `EmployeeId` / `RoleKey` | 唯一进程出生 ID / 稳定角色标识（不依赖混淆类名） |
| `EmployeeRequest` / `EmployeeLaunch` | 角色 `role` 与不可变值参数 `arguments`；`EmployeeRequest` 附可选全局唯一 `name`，`EmployeeLaunch` 附 `EmployeeId` |
| `EmployeeDescription` / `EmployeeConnection` / `EmployeeRef` | 出生描述（`launch`、`instanceToken`、`pid`/`uid`）、连接结果（`description` + `roleEndpoint`）、可传递引用（`launch`、`component`、`instanceToken`、`binder`） |
| `SpawnedEmployee` / `NamedEmployee` / `EmployeeInfo` | 创建返回（`EmployeeRef` + `endpoint`）、按名查询结果（已死时 `endpoint` 为空）、进程树状态快照（含 `state`、`exitCode`） |
| 各角色出生参数 | 按角色各自定义不可变 `Parcelable` 参数，完整清单见[角色清单与参数边界](../process/architecture.md#角色清单与参数边界) |
| 角色结果与状态类型 | `SentryState`（状态/`exitCode`/`pid`）、`DisplayState`（KMS 活跃、首帧呈现、剪贴板、IME 光标与独占区状态）；`ExecutorBootstrap`/`ExecutorReady`/`ProcessList`/`ExecutorUsageSnapshot` 为 `contracts/proto/` 单源 PB bytes |

`Role` 从 Android `Context` 读取目录（如 Sentry 的 `dataDir`、Executor 的 `codeCacheDir`），不经 `EmployeeLaunch` 或引导 PB 传递；FD 与 Binder 不入启动快照或数据库，不传原生堆指针。
