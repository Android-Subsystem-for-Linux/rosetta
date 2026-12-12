# Binder 协议与共享内存字节流

[文档目录](../../README.md) · [原生绑定](native-bindings.md) · [Executor 通道](executor-channel.md) · [进程树架构](../workers/architecture.md) · [术语表](../../guide/glossary.md)

**AIDL 只承载低频的管理、引导与控制面：Worker 进程树、容器内核控制、executor 引导、显示/音频宿主接口与 DevTools 接入。** guest 执行走原 systrap 共享内存，中断走[信号 pipe](executor-channel.md#执行端信号-pipe)，映射 FD 走 [D-Bus](executor-channel.md#d-bus-双向控制)，持久缓存由执行端直读写，Docker API 走 `engine` 的 Unix socket，音视频数据走各自原生通道，均不经过 Binder。

---

## 接口与调用方向

```mermaid
flowchart TB
    UI["App UI / 测试"] --> Sup["ISupervisor<br/>（:supervisor 进程）"]
    CLI["宿主机 devtools runsc"] -->|"content read /attach<br/>+ adb reverse gRPC"| Prov["DevToolsProvider<br/>（:supervisor 进程）"]
    Prov --> Sup
    Sup --> Tree["WorkerTree"]
    Tree -.->|"每 Worker 独立身份"| H["IWorkerHost<br/>子进程派生 · 资产 FD"]
    Tree --> W["IWorker<br/>connect · attachHost · trim · stop"]
    W --> C["WorkerConnection<br/>出生描述 + 角色专属 Binder"]
    subgraph Endpoints["角色专属 AIDL 接口"]
        CoreEP["核心执行接口<br/>IEngine · ISentry · IExecutor"]
        MediaEP["媒体扩展接口<br/>IDisplay · IAudio"]
    end
    C --> CoreEP & MediaEP
    Prov -->|"ISentry"| CoreEP
    UI --> CoreEP & MediaEP
```

| 接口 | 调用方向 | 传输模式与核心方法 |
|---|---|---|
| `ISupervisor` | App / Provider / 测试 → Supervisor | 全异步（`@AsyncBinder`）：`spawn(WorkerRequest)` → `SpawnedWorker`、`find(name)` → 可空 `NamedWorker`、`listWorkers()` → `ParcelableList<WorkerInfo>`、`stopWorker(WorkerId)` |
| `IWorkerHost` | Worker → Supervisor | 全异步：`spawn(WorkerRequest)`、`stop(child)`、`exited(code)`、`openAssetFd(name)` → `AssetFileResult` |
| `IWorker` | Supervisor → `WorkerService` | 异步：`connect()`、`attachHost(IWorkerHost)`、`children()`、`trim()`；单向：`oneway stop(expectedId)` 匹配出生 ID 后自终止 |
| `ISentry` | 父进程 / DevTools → `SentryRole` | 异步：生命周期（`initialize`/`start`/`pause`/`resume`/`checkpoint`/`restore`/子容器）、查询与 cgroup（`processes`/`memoryUsage`/`stats`/`*CgroupControl`/`updatePidsLimit`）、网络（`connect`/`redirect`/`*NetworkInterface`/`*Route`）、文件与 exec（`statPath`/`archivePath`/`extractToDir`/`exec`）。同步（`Role.syncBinder`）：瞬时查询（`state`/`executorUsage`/`cpuFeatures`/`syscallCompatibility`/`listTrace`）、`signal`/`signalForeground`/`setLogLevel`/监听订阅、`createTrace`/`deleteTrace` 与非阻塞 `SharedByteStream` 建链 |
| `ISentryListener` | `SentryRole` → 订阅者 | `oneway onExit(code)`；订阅时已退出则立即通知 |
| `IEngine` | App / 测试 → `EngineRole` | 全异步：`socketPath()`、`readConfig()`、`updateConfig(json)`（`SIGHUP` 热重载 `daemon.json`）、`probeRegistry(target)`（分步探测镜像源连通性 JSON） |
| `IExecutor`（NDK Binder） | Sentry Go → Executor Rust | 单源 `IExecutor.aidl` 经 `aidl --lang=ndk --min_sdk_version=29` 生成 C++ `BpExecutor`/`BnExecutor`，无 Java Stub：`attach`、`createThread`、`startThread`；详见 [Executor 通道](executor-channel.md#引导消息与就绪握手) |
| `IDisplay` | App / Engine → `DisplayRole` | 异步：`attachSurface`、`detachSurface`；同步：`socketDirectory`、`state`、监听注册；单向 `oneway`：缩放、显示指标、视口、输入、剪贴板与 IME |
| `IAudio` | App / Engine → `AudioRole` | 同步 `socketPath()`（`Role.syncBinder`） |

`IWorker` 只承载进程层公共动作，不接受 role 字符串或通用命令；`WorkerConnection` 携带业务 Binder，再由 `RoleFactory.asInterface` 适配为专属 AIDL 类型。OCI root/bind 由 Sentry 内 decorfs 直接挂载，不经过 Binder；`DevToolsProvider` 接入与冷启动握手见[协议与启动握手](../devtools/protocol.md)。

---

## 协程异步交接（`ParcelCancellableContinuation<T>`）

阻塞、I/O、持锁或跨进程级联的 AIDL 方法不在 Binder 线程池内调用 `runBlocking`，统一经 `framework/worker/runtime` 的 `ParcelCancellableContinuation<T : Parcelable?>`（基于 `IParcelContinuation.aidl`、`ParcelResult.aidl`、`IAsyncCancel.aidl` 及载荷包装 `ParcelUnit`、`ParcelableSlz<T>`、`ParcelableList<T>`）以 `oneway` 方法完成异步交接：

```mermaid
sequenceDiagram
    participant C as 调用方协程
    participant P as ParcelCancellableContinuation<br/>(Channel · IParcelContinuation.Stub)
    participant S as 服务端 Abstract*Stub (scope)
    C->>P: suspendCancellableCoroutine 构造续体<br/>对目标 IBinder 挂接 DeathRecipient
    C->>S: oneway foo(..., cont)（立即释放调用方）
    S->>S: scope.launch 启动业务协程<br/>cont.invokeOnCancellation { job.cancel() }
    S-->>P: onCancelToken(IAsyncCancel) + 对客户端挂接 DeathRecipient
    alt 正常完成或业务异常
        S-->>P: onResume(ParcelResult)（携带 PARCELABLE_WRITE_RETURN_VALUE）
        P-->>C: resumeWith(Result<T>)，自动解绑 DeathRecipient
    else 调用方协程取消或客户端崩溃
        C->>P: invokeOnCancellation
        P-->>S: IAsyncCancel.cancel()（或服务端收到 DeathRecipient）
        S->>S: job.cancel() 穿透至 Room / ServiceBinding / goasync
    else 服务端进程崩溃
        S--xP: DeathRecipient 触发
        P-->>C: resumeWith(DeadObjectException)
    end
```

- **KSP2 零样板生成（`@AsyncBinder`）**：AIDL 接口经 `@JavaPassthrough` 标注 `@AsyncBinder`（可空载荷标注 `@androidx.annotation.Nullable`），`framework/worker/ksp` 的 `AsyncBinderProcessor` 自动在同包生成客户端同名 `suspend` 扩展函数与服务端 `Abstract<Stem>Stub(scope)` 基类。
- **双端零阻塞**：客户端 `FLAG_ONEWAY` 写入内核缓冲后即挂起（无需切 `Dispatchers.IO`）；服务端在微秒级派发至 `scope` 后立即归还 Binder 线程。
- **FD 自动移交与异常映射**：`ParcelResult.writeToParcel` 传递 `Parcelable.PARCELABLE_WRITE_RETURN_VALUE`，使携带 FD 的 `Parcelable`（`ParcelFileDescriptor`、`AssetFileResult`、`SharedByteStream`）写出后自动关闭发送端 FD。异常复用 `Parcel.writeException()`/`readException()` 还原标准运行时异常（`IllegalArgumentException`/`IllegalStateException`/`SecurityException`/`UnsupportedOperationException`/`NullPointerException`/`BadParcelableException`），其余异常（含服务端退出导致的 `CancellationException`）统一映射为 `IllegalStateException`，避免静默中止调用方协程树。

---

## Protobuf 载荷直传

跨 Binder 的 Protobuf 载荷（唯一 schema 在 `contracts/proto/`）在 `ISentry` 与 `IExecutor` 线协议上统一以原始 `byte[]`（异步返回用 `ParcelableSlz<byte[]>`）直传，不定义镜像 `.aidl` 消息：

- **Go ↔ Go 零解包直通**：`EngineContainerHost` 与 `SentryEndpoint` 直接透传 `ByteArray`，引擎与 Sentry 间的 `Rootfs`、`ExecRequest`、`NetworkInterface`、`Route`、`ProcessList`、`ContainerStats`、`PathStat`、`ExtractOptions`、`FileOpResult` 在 Kotlin 层零次编解码（`SentryRole.Arguments.rootfs` 亦经 `RootfsParceler` 直读写 `byte[]`）。
- **查询与事件接口**：`ISentry.cpuFeatures()`/`syscallCompatibility()` 在容器启动前即可查询；`ISentry.createTrace()`/`listTrace()`/`traceMetadata()`/`streamTrace()`/`deleteTrace()` 管理 seccheck 会话（关闭流不删除会话），口径见 [DevTools CLI 概览](../devtools/overview.md#流式诊断指标trace-与-events)。

---

## 共享内存字节流（`SharedByteStream`）

`SharedByteStream`（`com.github.rosetta.worker.parcel.SharedByteStream`）是通用框架的大块顺序输出接口，供 `ISentry.readFile()`、`dumpStacks()`、`profile()`、`metricMetadata()`、`exportMetrics()`、`traceMetadata()` 与 `streamTrace()` 向 App UI 或 `DevToolsProvider` 传输大块数据。

```mermaid
flowchart TB
    S["Sentry Go 生产者<br/>（8 × 16 KiB 环形槽）"] -->|"逐槽写入"| M["共享 memfd"]
    S <-->|"ready_bytes / consumed / finished"| C["Unix 控制 socket"]
    M -->|"FileChannel 按偏移读取"| R["Android SharedByteStream"]
    C <--> R
    R --> UI["App UI 消费端"]
    R --> D["DevToolsProvider（:supervisor）"] -->|"h2c gRPC stdout 帧"| CLI["宿主机 devtools runsc"]
```

- **交付与读取**：Parcel 传递 memfd、控制 socket 读端、总容量与槽大小（当前 8 × 16 KiB，与 runsc 输出分块一致）。首次读取前可跨层转交，最终消费方独占读取（`read(ByteBuffer)` / `copyTo(OutputStream)`）并负责关闭两个 FD。
- **控制帧（`contracts/proto/rosetta/hosted/stream.proto`，独立零 gRPC 目标 `//contracts/proto:stream_proto_jvm`）**：长度前缀 Protobuf，两端按槽序各自维护游标：`ready_bytes` 发布本槽有效字节数 → 消费方读完回送 `consumed` 归还槽位（环满阻塞写、空环阻塞读）→ 末尾发送 `finished`（空串表正常 EOF 返回 `-1`，非空串为错误）。
- **取消与隔离**：消费方关闭控制 FD 即取消生产；文件读取占用 guest VFS 期间不持运行时控制锁，checkpoint 或容器关闭会先中止在途读取。

### 容器连接

`ISentry.connect(network, address)` 返回 Unix socket 的 `ParcelFileDescriptor`：`tcp` 支持 `shutdown(SHUT_WR)` 半关闭；`udp` 使用 `SOCK_SEQPACKET` 按报文收发。`redirect` 为反向转发；语义边界见[连接与转发](../kernel/network.md#连接与转发)。

---

## 核心 Parcelable 契约

| 类型 | 关键字段与用途 |
|---|---|
| `WorkerId` / `RoleKey` | 唯一进程出生 ID / 稳定角色标识（不依赖混淆类名） |
| `WorkerRequest` / `WorkerLaunch` | `role`、`arguments`（角色不可变值参数），`WorkerRequest` 附可选全局唯一 `name`，`WorkerLaunch` 附 `WorkerId` |
| `WorkerDescription` / `WorkerConnection` / `WorkerRef` | 出生描述（`launch`、`instanceToken`、`pid`/`uid`）、连接结果（`description` + `roleEndpoint`）、可传递引用（`launch`、`component`、`instanceToken`、`IWorker`） |
| `SpawnedWorker` / `NamedWorker` / `WorkerInfo` | 创建返回（`WorkerRef` + `endpoint`）、按名查询结果（已死时 `endpoint` 为空）、进程树状态快照（含 `state`、`exitCode`） |
| 各角色出生参数 | `SentryRole.Arguments`（`containerId`、`specJson`、`rootfs`、可选 `bundlePath`）；`ExecutorRole.Arguments`（`nativeThreads`）；`EngineRole.Arguments` / `AudioRole.Arguments`（空对象）；`DisplayRole` 使用 `StringArgument`（JSON `LaunchConfig`：`containerId`、可选 `vulkanDriverPath`） |
| 角色结果类型 | `SentryState`（状态/`exitCode`/`pid`）；`AssetFileResult`（APK 资产 FD 或 errno）；`ExecutorBootstrap` / `ExecutorReady` / `ProcessList` / `ExecutorUsageSnapshot` 均为 `contracts/proto/` 单源 PB bytes |

`Role` 从 Android `Context` 读取目录（如 Sentry 的 `dataDir`、Executor 的 `codeCacheDir`），不经 `WorkerLaunch` 或引导 PB 传递；FD 与 Binder 不入启动快照或数据库，不传原生堆指针。
