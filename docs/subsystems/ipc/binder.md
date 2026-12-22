# Binder RPC 协议与共享内存字节流

[文档目录](../../README.md) · [原生绑定](native-bindings.md) · [Executor 通道](executor-channel.md) · [进程树架构](../process/architecture.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/binder/` · `framework/foundation/kotlin/` · `contracts/parcel/`

**Binder 只承载低频的管理、引导与控制面：Employee 进程树、容器内核控制、executor 引导与映射控制、显示/媒体/外设宿主接口与 DevTools 接入。** Kotlin ↔ Kotlin 跨进程接口全部由独立的 `framework/binder/` 模块（纯 Kotlin `@BinderService` 声明 + KSP2 生成强类型 `Proxy`/`Stub`）承载，彻底移除 Kotlin 侧 `.aidl` 与逐调用续体对象；全仓仅保留单源 `IExecutor.aidl` / `ExecutorAttachResult.aidl` 供 Go ↔ Rust NDK Binder 使用。guest 执行走 `platform/asl` 共享协议区，中断走[信号 pipe](executor-channel.md#执行端信号-pipe)，持久缓存由执行端直读写，Docker API、蓝牙与音视频/外设数据走各自原生通道，均不经过 Binder。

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
    E --> C["EmployeeConnection<br/>出生描述 + 工种专属 Binder"]
    subgraph Endpoints["工种专属接口"]
        CoreEP["核心执行与引擎接口<br/>SentryControl · IExecutor(NDK) · EngineControl"]
        MediaEP["显示与媒体接口<br/>DisplayControl · AudioControl · CodecControl · CameraControl"]
        DevEP["硬件外设接口<br/>BluetoothControl · TpmControl"]
    end
    C --> CoreEP & MediaEP & DevEP
    Prov -->|"SentryControl"| CoreEP
    UI --> CoreEP & MediaEP & DevEP
```

| 接口 | 调用方向 | 传输模式与核心方法 |
|---|---|---|
| `Boss` | App / Provider / 测试 → Boss | 全 `suspend`：`spawn(EmployeeRequest)` → `SpawnedEmployee`、`find(name)` → `NamedEmployee?`、`listEmployees()` → `List<EmployeeInfo>`、`stopEmployee(EmployeeId)` |
| `EmployeeHost` | Employee → Boss | 全 `suspend`：`spawn(EmployeeRequest)`、`ensureSingleton(TradeKey)`、`stop(child)`、`exited(code)`、`acquireForegroundService(token, typeMask)`、`releaseForegroundService(token)` |
| `EmployeeControl` | Boss → `EmployeeService` | `suspend`：`connect()`、`attachHost(EmployeeHost)`、`children()` → `List<EmployeeRef>`、`trim()`；`@Oneway`：`stop(expectedId)` 匹配出生 ID 后自终止 |
| `SentryControl` | 父进程 / DevTools → `SentryTrade` | `suspend`：容器与子容器生命周期（`initialize`/`start`/`pause`/`resume`/`checkpoint`/`restore` 等）、进程/统计/cgroup 控制、网络与转发、文件归档与 `exec`；同步：瞬时状态/能力/诊断查询、信号、trace 会话与非阻塞 `SharedReadableChannel` 建链（完整方法见[原生绑定](native-bindings.md#入口与工种方法契约)） |
| `SentryListener` | `SentryTrade` → 订阅者 | `@Oneway onExit(code)`；订阅时已退出则立即通知 |
| `ExecSessionControl` / `ExecSessionListener` | 引擎 / DevTools ↔ `SentryTrade` | 同步：`signal`、`signalForeground`、`addListener(ExecSessionListener)`；回调 `@Oneway onExit(code)` |
| `EngineControl` | App / 测试 → `EngineTrade` | 全 `suspend`：`socketPath()`、`readConfig()`、`updateConfig(json)`（`SIGHUP` 热重载 `daemon.json`）、`probeRegistry(target)`（分步探测镜像源连通性 JSON） |
| `IExecutor`（NDK Binder） | Sentry Go → Executor Rust | 单源 `IExecutor.aidl` / `ExecutorAttachResult.aidl` 经 `aidl --lang=ndk --min_sdk_version=29` 生成 C++ `Bp`/`Bn` 绑定，无 Java Stub：承载 `attach`（返回 `ExecutorReady` 与 `/proc/self/{fd,limits}` 只读 FD）、`createThread`、`filesUpdated` 以及 `oneway setProcessName` / `setProcessPriority`；详见 [Executor 通道](executor-channel.md#引导消息与就绪握手) |
| `DisplayControl` / `DisplaySessionListener` | App / 测试 ↔ `DisplayTrade` | `suspend`：`attachSurface`、`detachSurface`、`setClipboard`；同步：`socketDirectory`、`state`、`openInputChannel`、`registerListener`/`unregisterListener`（基于 `BinderCallbackRegistry`）；`@Oneway`：缩放、显示指标、安全区、视口、`setImeOcclusion` 与回调事件 |
| `AudioControl` / `CodecControl` / `CameraControl` | App / Sentry / 测试 → 媒体工种 | 全 `suspend`：`socketPath()`（分别返回 `run/audio/pulse/native`、`run/codec/video`、`run/camera/camera`） |
| `BluetoothControl` | App / Sentry / 测试 → `BluetoothTrade` | 全 `suspend`：`socketPath()`（`run/bluetooth/bt.sock`）、`refreshAdapter()`（用户授予权限后即时刷新适配器状态） |
| `TpmControl` | Sentry / 测试 → `TpmTrade` | 同步：`socketPath()`（返回 `<dataDir>/run/tpm/<hex16>/tpm`） |
| `DisplayExtension` | `DevToolsProvider`（`:boss`）→ 主进程（`MainStage`） | `suspend`：`open(containerId, containerName)`、`close()`；经 `framework/binder/discovery`（`BinderDiscovery`）无中心广播发现，详见[去中心化跨进程服务发现](#去中心化跨进程服务发现frameworkbinderdiscovery)与[DevTools 端点发现](../devtools/protocol.md#跨进程端点发现binderdiscovery) |

`EmployeeControl` 只承载进程层公共动作，不接受 trade 字符串或通用命令；`EmployeeConnection` 携带业务 `IBinder`，再由 `TradeFactory.asClient` / `asBinder` 在工种边界适配为专属 Kotlin 接口。OCI root/bind 由 Sentry 内 decorfs 直接挂载，不经过 Binder；`DevToolsProvider` 接入与冷启动握手见[协议与启动握手](../devtools/protocol.md)。

---

## 协程异步 Binder RPC（`framework/binder`）

`framework/binder/{annotations,ksp,runtime}`（包 `com.github.asl.binder`）是完全独立于进程框架业务的通用 Kotlin 协程 Binder RPC 框架：

- **声明即契约**：服务接口只写标准 Kotlin `interface` 并标注 `@BinderService`——`suspend fun` 表示双端非阻塞异步调用，`@Oneway fun` 表示单向异步，普通 `fun` 表示同步短调用；原生支持基础类型、`String`、`ByteArray`、`IBinder`、`Parcelable`（含 `@Parcelize`、多态与可空）、`List<T>`、`Array<T>` 及嵌套 `@BinderService`，无需 `ParcelUnit`/`ParcelableSlz`/`ParcelableList` 包装类或任何 `.aidl` 文件。
- **KSP2 代码生成**：`BinderServiceProcessor` 在同包生成 `<Name>Binder` 对象，提供 `asClient(binder)`、`asBinder(impl, scope)`（纯同步/单向服务还提供 `asBinder(impl)` 与保留句柄身份的 `bind(impl)`），内含继承 `BinderRpcClient` 的 `Proxy` 与继承 `BinderRpcStub` 的 `Stub`。`asClient` 始终返回经过 `Parcel` 编解码的 `Proxy`，确保同进程调用与跨进程调用保持一致的 FD/`Surface` 所有权语义。
- **进程级多路复用回包（`BinderReplyRouter`）**：整个客户端进程全局只注册 **1 个** `BinderReplyRouter` `Binder` 节点，按单调递增 `callId` 路由所有在途 `suspend` RPC 的回包，并将 `IBinder.linkToDeath` 按目标去重引用计数。服务端对每个客户端进程持有的 `BinderProxy` 恒为 **O(1)**，每次 `suspend` RPC 仅产生 2 次单向 `transact`（请求 + 回包），彻底消除每调用创建临时回调 Binder 的分配开销与跨进程 GC 循环泄漏。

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

- **FD 自动移交与迟到关闭**：服务端写回结果时统一传入 `Parcelable.PARCELABLE_WRITE_RETURN_VALUE`，使返回 `ParcelFileDescriptor`、`SharedReadableChannel`/`SharedWritableChannel` 等 FD 载荷在写出 `Parcel` 后自动关闭发送端句柄；客户端在 `BinderReplyRouter.onTransact` 返回前同步完成反序列化保证句柄有效。KSP 编译期强制要求携带 `ParcelFileDescriptor` 的 `suspend` 返回类型实现 `Closeable`，使调用方已取消时 `BinderReplyRouter` 能自动关闭迟到回包中的 FD。
- **异常映射**：`BinderRpc` 统一编解码 6 类标准运行时异常（`IllegalArgumentException`、`IllegalStateException`、`SecurityException`、`UnsupportedOperationException`（含其子类 `FeatureNotInstalledException`，缺失可选 Split APK 时跨进程透传消息）、`NullPointerException`、`BadParcelableException`），其余异常（含服务端退出导致的 `CancellationException`）统一映射为 `IllegalStateException`，避免静默中止调用方协程树。
- **回调注册表（`BinderCallbackRegistry<T>`）**：取代仅面向 `IInterface` 的 `RemoteCallbackList`，按底层 `IBinder` 索引回调并自动在远端死亡时摘除；需配对 `register`/`unregister` 的回调通过 `<Listener>Binder.bind(impl)` 固定单个 `Stub` 实例身份。

---

## 去中心化跨进程服务发现（`framework/binder/discovery`）

`framework/binder/discovery`（包 `com.github.asl.binder.discovery`）作为与 `runtime` 并列的独立子模块（避免向全仓工种依赖的纯 RPC `runtime` 引入 `framework/foundation/kotlin`），提供零 Manifest 组件、无中心 Broker、零 Hilt 依赖的同 UID 动态 `@BinderService` 端点发现：

- **公开接口（`BinderDiscovery.get(context)`）**：提供 `publish(scope, service, impl, name = service.descriptor): AutoCloseable`、`await(service, name, timeout)` 与 `invoke(service, name, waitTimeout, callTimeout, block)`（消费端直接消费 KSP 生成的 `BinderServiceDescriptor<T>`，超时均采用 `kotlin.time.Duration`）。
- **角色分离懒注册与零启动成本**：首次 `publish` 注册 `QUERY` 动态接收器，首次 `await`/`invoke` 注册 `PUBLISHED`/`UNPUBLISHED` 动态接收器，全部采用 `ContextCompat.registerReceiver(..., QueuedWork.handler, RECEIVER_NOT_EXPORTED)`（API 29–32 依赖 `androidx.core` 自动合并的 `${applicationId}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION` 签名权限）；未参与发现的 `:employee*` 进程零注册、零唤醒。所有广播均携带显式 `package`、`FLAG_RECEIVER_FOREGROUND` 与嵌套 `Bundle`（纯原语 + `Bundle.putBinder`，零自定义 `Parcelable` 与 Split `ClassLoader` 风险）。
- **单播查询与无阻塞因果栅栏**：缓存未命中时触发无父 `Job` 的单飞 `ACTION_QUERY`（1 条不调用 `abortBroadcast()` 的 `sendOrderedBroadcast`），携带每轮新建的内部同步 `@BinderService` 回调 `DiscoverySnapshotSink`。发布端在 `QueuedWork.handler` 短锁拍快照后通过 `goAsync()` 切至 `Dispatchers.IO` 调用 `DiscoverySnapshotSink.deliver(...)` 并于 `finally` 调 `pending.finish()`——既不阻塞共享 `QueuedWork.handler`（避免触发系统 `Activity.onStop()` 的主线程 `QueuedWork.waitToFinish()` ANR），又保证 AMS 触发 `resultReceiver` 前全部健康发布端快照已入表；栅栏另配 2 s 安全定时器防冻结进程拖死，且 `timeout > 0` 路径非阻塞触发查询直接等 `revision` 唤醒，不被冻结 peer 拖慢或击穿短超时。
- **一致性与生命周期保障（`DiscoveryStore`）**：发布端经专用 `publishLock` 串行本地表与出站广播保证 FIFO，释放锁后再挂 `Job.invokeOnCompletion`；消费端按 `PeerId(pid, epoch)` 与单调序号维护同 peer 严格升序桶（应对 Activity 重建新 `onCreate` 先于旧 `onDestroy` 及乱序快照）、以 `queryId` 原子门禁与在途 `tombstones` 防止乱序快照复活僵尸端点（全部查询结束后清空，稳态内存 O(0)）、入桶仅验线协议 `descriptor`（零跨进程 IPC）并在调用协程做权威 `binder.interfaceDescriptor` 校验，远端条目统一挂接 `DeathHandle` 自动剔除并在死 peer 清空后回收状态。
- **Android 14+ Cached App Freezer 边界**：若发布端进程退后台已被冻结而消费端才首次冷启动发 `QUERY`，系统 ModernBroadcastQueue 可能延迟投递上下文广播直至解冻（触发 2 s 栅栏超时）；需要后台无 FGS 保活常驻响应的能力仍应作为 `Trade` 经 `BossService` 托管。

---

## Protobuf 载荷直传

跨 Binder 的 Protobuf 载荷（唯一 schema 在 `contracts/proto/`）在 `SentryControl` 与 `IExecutor` 线协议上统一以原始 `ByteArray` 直传，不定义镜像 Parcelable 或 `.aidl` 消息：

- **Go ↔ Go 零解包直通**：`EngineContainerHost` 与 `SentryEndpoint` 在 `SentryControl` RPC 上直接透传原始 `ByteArray`，引擎与 Sentry 间的子容器 `Rootfs`、`ExecRequest`、`NetworkInterface`、`Route`、`ProcessList`、`ContainerStats`、`PathStat`、`ExtractOptions`、`FileOpResult` 在 Kotlin 层零次编解码（根容器出生参数 `SentryArguments.rootfs` 持有强类型 `Rootfs`，在 Parcel 中经 `RootfsParceler` 读写字节、在 `boss.db` JSON 中以 Base64 持久化）。
- **查询与事件接口**：`SentryControl.cpuFeatures()`/`syscallCompatibility()` 在容器启动前即可查询；`SentryControl.createTrace()`/`listTrace()`/`traceMetadata()`/`streamTrace()`/`deleteTrace()` 管理 seccheck 会话（关闭流不删除会话），口径见 [DevTools CLI 概览](../devtools/overview.md#流式诊断指标trace-与-events)。

---

## 共享内存字节通道（`SharedReadableChannel` / `SharedWritableChannel`）

`SharedReadableChannel` / `SharedWritableChannel`（`com.github.asl.foundation.io`，由 `framework/foundation/rust/jvm` 产出 `libasl.foundation.jvm.so` 经 UniFFI 0.33 提供零拷贝 Rust 底座）是基于 `AbstractInterruptibleChannel` 的标准 NIO 读写通道，供 `SentryControl.readFile()`、`dumpStacks()`、`profile()`、`metricMetadata()`、`exportMetrics()`、`traceMetadata()` 与 `streamTrace()` 向 App UI 或 `DevToolsProvider` 传输大块数据，也支持 `SharedByteChannels.openPair()` 创建对称读写端对。

```mermaid
flowchart TB
    S["Sentry Go / Rust 生产者<br/>（8 × 16 KiB 环形槽）"] -->|"逐槽写入"| M["共享 memfd"]
    S <-->|"SOCK_SEQPACKET<br/>ready_bytes / consumed / finished"| C["Unix 控制 socket"]
    M -->|"Rust MmapGuard + UniFFI &mut [u8] 零拷贝直填 DirectByteBuffer"| R["SharedReadableChannel<br/>（AbstractInterruptibleChannel + Parcelable）"]
    C <--> R
    R --> UI["App UI 消费端"]
    R --> D["DevToolsProvider（:boss）"] -->|"h2c gRPC stdout 帧"| CLI["宿主机 devtools runsc"]
```

- **外观与零拷贝**：共同继承密封基类 `SharedByteChannel` 并分别实现标准 `java.nio.channels.ReadableByteChannel` / `WritableByteChannel` 与 `InterruptibleChannel`（写端另提供 `finish(error)` 显式发送 EOF 或生产者错误）；传入 `DirectByteBuffer` 时经 UniFFI 0.33 `&mut [u8]`/`&[u8]` 一步零拷贝读写，传入堆 `ByteBuffer` 或经 `Channels.newInputStream`/`newOutputStream` 适配时透明走复用直接缓冲区（同属 `libasl.foundation.jvm.so` 的 `com.github.asl.foundation.uds` `UnixSocket`/`UnixServerSocket` 亦复用这套零 Tokio Rust 底座）。
- **`Surface` 风格 `Parcelable` 交接**：显式实现 `Parcelable`（`describeContents() = CONTENTS_FILE_DESCRIPTOR`），Parcel 仅序列化最小协议游标状态与 2 个 FD（`memory`、`control`），不序列化原生指针或 Binder 代理。建链与反序列化阶段懒挂载（不触发 `libasl.foundation.jvm.so` 加载与 `mmap`）；支持首次 I/O 前与读写中途无损转交——带 `PARCELABLE_WRITE_RETURN_VALUE` 写出时同步解映射并释放本端句柄，带 `flags = 0` 写出时仅复制 FD 且本端关闭绝不 `shutdown` 对端 socket。
- **控制帧（`contracts/proto/asl/hosted/stream.proto`）**：Go 与 Rust 双端统一走 `AF_UNIX` `SOCK_SEQPACKET` 裸 Protobuf 原子帧（零长度前缀、零用户态预读）：`ready_bytes` 发布本槽有效字节数 → 消费方读完回送 `consumed` 归还槽位（环满阻塞写、空环阻塞读）→ 末尾发送 `finished`（空串表正常 EOF 返回 `-1`，非空串为错误）。
- **取消与隔离**：Rust 侧通过进程本地 `eventfd` 协同 `poll` 阻塞等待；`close()` 或协程 `runInterruptible` 触发 `Thread.interrupt()`（经 `AbstractInterruptibleChannel.implCloseChannel()`）立即唤醒阻塞中的读/写并确定性 `munmap` 与关闭 FD，对端感知控制 socket 关闭即取消生产。文件读取占用 guest VFS 期间不持运行时控制锁，checkpoint 或容器关闭会先中止在途读取。

### 容器连接

`SentryControl.connect(network, address)` 返回 Unix socket 的 `ParcelFileDescriptor`：`tcp` 支持 `shutdown(SHUT_WR)` 半关闭；`udp` 使用 `SOCK_SEQPACKET` 按报文收发。`redirect` 为反向转发；语义边界见[连接与转发](../kernel/network.md#连接与转发)。

---

## 核心 Parcelable 契约

| 类型 | 关键字段与用途 |
|---|---|
| `EmployeeId` / `TradeKey` | 唯一进程出生 ID / 稳定工种标识（不依赖混淆类名） |
| `EmployeeRequest` / `EmployeeLaunch` | `trade`、`arguments`（工种不可变值参数），`EmployeeRequest` 附可选全局唯一 `name`，`EmployeeLaunch` 附 `EmployeeId` |
| `EmployeeDescription` / `EmployeeConnection` / `EmployeeRef` | 出生描述（`launch`、`instanceToken`、`pid`/`uid`）、连接结果（`description` + `tradeEndpoint`）、可传递引用（`launch`、`component`、`instanceToken`、`binder`） |
| `SpawnedEmployee` / `NamedEmployee` / `EmployeeInfo` | 创建返回（`EmployeeRef` + `endpoint`）、按名查询结果（已死时 `endpoint` 为空）、进程树状态快照（含 `state`、`exitCode`） |
| 各工种出生参数 | `SentryArguments`（`contracts/parcel/hosted`：`containerId`、`specJson`、`rootfs`、可选 `bundlePath`）；`ExecutorArguments`（`contracts/parcel/hosted`：`nativeThreads`）；`EngineTrade` / `AudioTrade` / `BluetoothTrade` / `CodecTrade` / `CameraTrade` 共用 `EmptyArgument`（`contracts/parcel/process`）；`DisplayTrade` 在 `runtime/display/kotlin/server` 内部持有 `DisplayArguments`（`containerId`、可选 `vulkanDriverPath`）；`TpmTrade` 在 `runtime/tpm/kotlin` 内部持有 `TpmArguments`（`containerId`、可选 `slotName`） |
| 工种结果与状态类型 | `SentryState`（`contracts/parcel/hosted`：状态/`exitCode`/`pid`）；`DisplayState`（`contracts/parcel/display`：KMS 活跃、首帧呈现、剪贴板、IME 光标与独占区状态）；`ExecutorBootstrap` / `ExecutorReady` / `ProcessList` / `ExecutorUsageSnapshot` 均为 `contracts/proto/` 单源 PB bytes |

`Trade` 从 Android `Context` 读取目录（如 Sentry 的 `dataDir`、Executor 的 `codeCacheDir`），不经 `EmployeeLaunch` 或引导 PB 传递；FD 与 Binder 不入启动快照或数据库，不传原生堆指针。
