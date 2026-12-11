# Binder 协议与共享内存字节流

[文档目录](../../README.md) · [原生绑定](native-bindings.md) · [Executor 通道](executor-channel.md) · [术语表](../../guide/glossary.md)

**AIDL 只承载低频的管理、引导与控制面：Worker 进程树、容器内核控制、executor 引导、显示/音频宿主接口与 DevTools 接入。** guest 执行走原 systrap 共享内存，中断走[信号 pipe](executor-channel.md#执行端信号-pipe)，映射 FD 走 [D-Bus](executor-channel.md#d-bus-双向控制)，持久缓存由执行端自行读写，Docker API 走 `engine` 的 Unix socket，音视频数据走各自的原生通道，均不经过 Binder。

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

| 接口 | 调用方向 | 方法与职责 |
|---|---|---|
| `ISupervisor` | App / Provider / 测试 → Supervisor | 全部经 `oneway + ParcelCancellableContinuation<T>` 异步交接：`spawn(WorkerRequest)` → `SpawnedWorker`，创建顶层 Worker；`find(name)` → 可空 `NamedWorker`；`listWorkers()` → `ParcelableList<WorkerInfo>`；`stopWorker(WorkerId)` 停止 Worker 及其后代并等待死亡后删除记录 |
| `IWorkerHost` | Worker → Supervisor | 全部经 `oneway + ParcelCancellableContinuation<T>` 异步交接：`spawn(WorkerRequest)` 创建本 Worker 的子进程（支持命名子 Worker，如 `display:<containerId>`）；`stop(child)` 停止子进程树；`exited(code)` 记录退出码；`openAssetFd(name)` → `AssetFileResult` |
| `IWorker` | Supervisor → `WorkerService` | `connect()` → `WorkerConnection`、`attachHost(IWorkerHost)`（创建后与 Supervisor 重启后各一次）、`children()` → `ParcelableList<WorkerRef>`、`trim()` 均经 `oneway + ParcelCancellableContinuation<T>` 异步交接；`oneway stop(expectedId)` 匹配出生 ID 后自终止，不等待回复 |
| `ISentry` | 父进程 / DevTools → sentry | 阻塞/I/O/网络/cgroup/生命周期方法经 `oneway + ParcelCancellableContinuation<T>` 异步交接：`initialize()` → `SentryState`、`start`、`createSubcontainer`/`startSubcontainer`/`destroySubcontainer`、`pause`/`resume`、`checkpoint`/`restore`、`processes`/`memoryUsage`/`stats`、`readCgroupControl`/`writeCgroupControl`/`updatePidsLimit`、`connect`/`redirect`/`addNetworkInterface`/`removeNetworkInterface`/`addRoute`/`removeRoute`、`statPath`/`archivePath`/`extractToDir`、`exec` → `ExecSessionRef`。瞬时内存查询、信号、trace 控制、监听订阅与非阻塞 `SharedByteStream` 建链保持同步（`Role.syncBinder`，零 `runBlocking`） |
| `ISentryListener` | sentry → 订阅者，oneway | `onExit(code)`，init 退出；订阅时已退出则立即通知 |
| `IEngine` | App / 测试 → engine | 全部经 `oneway + ParcelCancellableContinuation<T>` 异步交接：`socketPath()` 返回 `docker.sock` 路径；`readConfig()` / `updateConfig(json)` 读写 `daemon.json` 并经 `SIGHUP` 触发 dockerd 热重载；`probeRegistry(target)` 由 engine 进程执行镜像源连通性探测（DNS/TCP/TLS/v2/auth/manifest 分步耗时 JSON）。Docker API 仍走 `docker.sock`，不经过 Binder |
| `IExecutor`（NDK Binder） | sentry (Go) → executor (Rust) | 单源 `IExecutor.aidl` 经 `aidl --lang=ndk --min_sdk_version=29` 生成 C++ `BpExecutor`/`BnExecutor`（`libbinder_ndk.so`），不生成 Java Binder Stub、不经 UniFFI：`attach(ExecutorBootstrap bytes, memoryFile, control, kill)` → `ExecutorReady bytes`；`createThread(sysmsgId, interrupt)` → tid；`startThread(sysmsgId)` |
| `IDisplay` | App / Engine → `DisplayRole` | `attachSurface`、`detachSurface` 经 `oneway + ParcelCancellableContinuation<ParcelUnit>` 异步交接；`socketDirectory`、`state`、`registerListener`/`unregisterListener` 保持同步；缩放、视口、输入、剪贴板与 IME 保持 `oneway` 单向推送 |
| `IAudio` | App / Engine → `AudioRole` | `socketPath()` 保持瞬时同步（`Role.syncBinder`） |

`IWorker` 只承载进程层的共同动作，不接受任意 role 字符串、JSON 命令或通用 execute。角色业务不堆入 `IWorker`；AIDL 不要求角色接口继承 `IWorker`。`WorkerConnection` 用共同传输结构携带业务 Binder，再由该 `RoleFactory.asInterface` 适配专属接口；没有中央 endpoint 联合分支。

```mermaid
sequenceDiagram
    participant P as 父进程或 ISupervisor 调用方
    participant T as WorkerTree
    participant A as AMS
    participant W as WorkerService
    P->>T: spawn(WorkerRequest)
    T->>T: 事务占组件、登记 worker（父进程 / 名字）
    T->>A: 绑定普通 Worker 组件
    A->>W: 首次 onBind(WorkerLaunch)
    W->>W: 冻结身份，构造选定角色
    W-->>T: IWorker
    T->>W: connect()，核对出生
    T->>W: attachHost(本 Worker 的 IWorkerHost)
    T->>T: 条件提交 READY
    T-->>P: SpawnedWorker（WorkerRef + 角色 endpoint）
```

`stop` 放在共同 `IWorker`，不为每个角色复制进程退出协议；角色内部 `close` 为挂起函数，随后 `WorkerService` 终结自身。executor 的整进程退出不等待原生引擎 join，详见[最终退役](../workers/executor-pool.md#最终退役)。

executor 的 Sentry 绑定同时承担共享页回收前的死亡确认，停止不能提前释放它；原 Binder 死亡回调负责移除和解绑。等待期间不持有管理器锁或 Room 事务。executor 只获得执行引导 FD、原 systrap 和 native D-Bus；它的 Role 不使用收到的 `IWorkerHost`，也不接收 `ISupervisor` 或注册 Binder。

OCI root/bind 由 Sentry 内的 decorfs 直接固定和挂载，不经过 Binder、挂载批次或独立文件进程。

`DevToolsProvider` 运行在 `:supervisor` 进程以复用唯一 FGS 生命周期，通过 `SupervisorConnector` 维护共享 `ISupervisor` 绑定并在失效时按 SDK 规则重绑，冷启动经 gRPC `StartSupervisor` 通知宿主机 CLI 启动 FGS，见[协议与启动握手](../devtools/protocol.md)。`RunscEdge` 的 gRPC 方向与全部命令见[宿主 DevTools CLI](../devtools/overview.md)。跨语言直接参数、批量 PB 与 UniFFI 边界见[原生绑定](native-bindings.md)；PB 的数字 FD 只在同进程 FFI 交接，跨 Binder 使用 `ParcelFileDescriptor`。

## 协程异步交接（`ParcelCancellableContinuation<T>`）

阻塞、I/O、持锁或跨进程级联的 AIDL 方法不在 Binder 线程池内调用 `runBlocking`，统一通过 `framework/worker/runtime` 提供的纯 AIDL 协程续体包装 —— `com.github.rosetta.worker.parcel.ParcelCancellableContinuation<T : Parcelable?>`（实现标准 `Continuation<T>` 与 `Parcelable`，内部回调、结果载体与取消通道由 `IParcelContinuation.aidl`、`ParcelResult.aidl` 与 `IAsyncCancel.aidl` 定义，配合通用载荷类型 `ParcelUnit`、`ParcelableSlz<T>`、`ParcelableList<T>`）以 `oneway` 方法完成跨进程交接：

- **KSP2 零样板生成（`@AsyncBinder`）**：AIDL 接口通过 `@JavaPassthrough` 标注 `@AsyncBinder`（可空载荷方法标注标准 `@androidx.annotation.Nullable`），由 `framework/worker/ksp` 的 `AsyncBinderProcessor` 在同包 1:1 透传载荷类型 `T`，统一生成客户端同名 `suspend` 扩展函数与服务端 `Abstract<Stem>Stub(scope)` 基类。
- **调用方零阻塞**：生成的扩展函数直接使用标准 `suspendCancellableCoroutine { cont -> foo(..., ParcelCancellableContinuation(cont, this)) }`。`FLAG_ONEWAY` 将 Parcel 写入内核缓冲后即刻挂起协程，无需切 `Dispatchers.IO`，并对目标 `IBinder` 挂接 `DeathRecipient`（远端死亡立即以 `DeadObjectException` 唤醒）。
- **服务端零 Binder 线程占用**：`Abstract<Stem>Stub` 在 `scope` 上启动协程执行挂起实现并将结果交给 `cont.resumeWith(...)`，同时通过 `cont.invokeOnCancellation { job.cancel() }` 挂接客户端死亡监听与 `IAsyncCancel` 取消令牌；Binder 线程在微秒级释放。
- **双向取消与 FD 自动移交**：调用方协程取消或客户端崩溃会触发远端 `Job.cancel()` 穿透至 Room / `ServiceBinding` / `goasync.CancelHandle`。`ParcelResult.writeToParcel` 传递 `Parcelable.PARCELABLE_WRITE_RETURN_VALUE`，使携带 FD 的 `Parcelable`（如 `ParcelFileDescriptor`、`AssetFileResult`、`SharedByteStream`）在写出后由 Android 框架自动关闭发送端 FD。
- **原生异常编码与协程树隔离**：`ParcelResult` 直接复用 `Parcel.writeNoException()` / `Parcel.writeException()` / `Parcel.readException()` 还原标准运行时异常（`IllegalArgumentException`、`IllegalStateException`、`SecurityException`、`UnsupportedOperationException`、`NullPointerException`、`BadParcelableException`）；其余异常（含服务端自身退出引发的 `CancellationException`）统一映射为 `IllegalStateException`，不静默中止调用方的结构化并发作用域。

## 消息传输

跨 Binder 的 Protobuf 载荷（均由 `contracts/proto/` 单源 schema 定义）在 `ISentry` 与 `IExecutor` 线协议上统一以原始 `byte[]`（同步返回/入参直接传 `byte[]`，异步返回经 `ParcelableSlz<byte[]>` 传输）直传，不使用伪 `.aidl` 消息声明：

- **Go ↔ Go 零解包直通**：`EngineContainerHost` 与 `SentryEndpoint` 直接透传 `ByteArray`，引擎进程与 Sentry 进程之间的 `Rootfs`、`ExecRequest`、`NetworkInterface`、`Route`、`ProcessList`、`ContainerStats`、`PathStat`、`ExtractOptions`、`FileOpResult` 在 Kotlin 桥接层零次 Protobuf 编解码（`SentryRole.Arguments.rootfs` 在跨 `WorkerRequest` 传输时亦由 `RootfsParceler` 直接读写 `byte[]`）。
- **Kotlin 调用方直调 `ISentry`**：DevTools 与测试直接调用 `ISentry` 及其 KSP 生成的同名 `suspend` 扩展函数，按需使用 Protobuf `toByteArray()` / `parseFrom(...)`。

`ISentry.cpuFeatures()` 和 `syscallCompatibility()` 返回编码的 `CpuFeatures` 与 `SyscallCompatibility`，两项都可以在容器启动前查询，数据口径见 [CPU 特征与 syscall 表](../devtools/overview.md#cpu-特征与-syscall-表)。

`ISentry.createTrace()` 接收编码 `TraceCreateRequest`，`listTrace()` 返回编码 `TraceSessionList`；`traceMetadata()` 和 `streamTrace()` 返回由调用方关闭的 `SharedByteStream`。关闭流不删除会话，`deleteTrace()` 才结束会话，事件格式与丢弃规则见 [trace](../devtools/overview.md#trace)。

## 共享内存字节流（`SharedByteStream`）

`SharedByteStream`（`com.github.rosetta.worker.parcel.SharedByteStream`，位于 `framework/worker/runtime`）是通用框架的大块顺序输出接口。App UI、`DevToolsProvider` 与任意角色均可经 AIDL 传递同一种可关闭的 Parcelable。生产者包括 `ISentry.readFile()`、`dumpStacks()`、`profile()`、`metricMetadata()`、`exportMetrics()`、`traceMetadata()` 和 `streamTrace()`。

```mermaid
flowchart TB
    S["Sentry Go 生产者<br/>（8 × 16 KiB 环形槽）"] -->|"逐槽写入数据"| M["固定大小共享 memfd"]
    S <-->|"ready_bytes / consumed / finished"| C["Unix 控制 socket"]
    M -->|"FileChannel 按偏移读取"| R["Android SharedByteStream"]
    C <--> R
    R --> UI["App UI 消费端"]
    R --> D["DevToolsProvider（:supervisor）"]
    D -->|"h2c gRPC stdout 帧"| CLI["宿主机 devtools runsc"]
```

### 交付与读取

Parcel 传递 memfd、控制 socket 读端以及容量和槽大小。Binder 返回值把本层 FD 转给接收方，Supervisor 转交完整对象。流在第一次读取前可以转交，最后的接收方独占消费并负责关闭。

Sentry 可以把 Go Reader 的字节直接读入共享映射，也可以把写给 Go Writer 的字节复制入同一组槽。当前每流 8 个 16 KiB 槽，槽大小与 runsc 的输出分块一致。Kotlin 通过公开的 `FileChannel.read(buffer, offset)` 读取已发布的数据并推进缓冲区位置。调用方可以重复调用 `read()`，或用 `copyTo(OutputStream)` 逐块交付到文件。关闭消费端会释放它的两个 FD；共享页随最后的 FD 和映射释放。

### 发布与终态

控制消息由 `contracts/proto/rosetta/hosted/stream.proto`（独立 JVM 目标 `//contracts/proto:stream_proto_jvm`，零 gRPC 依赖）定义，使用长度前缀 Protobuf。两端都按槽序读取，游标由各端自己维护。

| 消息 | 语义 |
|---|---|
| `ready_bytes` | Go 写完槽后发布有效字节数 |
| `consumed` | Kotlin 读完该槽才归还它。环满时写端等待归还，空环时读端等待下一次发布 |
| `finished` | 排在最后一次发布之后。空字符串表示正常 EOF，其他值是生产者的错误 |

生产者等待最后的槽归还后关闭控制端。消费者读到成功终态时 `read()` 返回 `-1`，生产者错误或终态前断连会抛出异常。CLI 先发送已读取的字节，再发送错误和退出码。

消费者关掉控制 FD 时，Sentry 取消本次生产。文件读取占用 guest VFS 引用期间不持有运行时控制锁，等待空槽和等待 guest VFS 都能响应取消。checkpoint 和容器关闭先结束正在读取的 guest 文件，再保存或释放内核。栈输出的生命周期由 Sentry 进程持有。

## 容器连接

`ISentry.connect(network, address)` 返回 Unix socket 的 `ParcelFileDescriptor`：`tcp` 是双向流，调用方用 `shutdown(SHUT_WR)` 发送 EOF 后仍可读取响应；`udp` 是 `SOCK_SEQPACKET`，每条消息一个报文。Sentry 持有另一端并从容器的初始网络命名空间连接 `address`，关闭 FD 会回收转发。`redirect` 是反方向的转发。两者的行为与保存边界见[连接与转发](../kernel/capabilities.md#连接与转发)。

## 出生与连接类型

| 类型 | 字段与完整含义 |
|---|---|
| `WorkerId` | `value`：字符串，一次进程出生的唯一 ID |
| `RoleKey` | `value`：字符串，由 Role 实现声明的稳定 ID，不使用混淆类名 |
| `WorkerLaunch` | `id`：`WorkerId`；`role`：`RoleKey`；`arguments`：该角色的 Parcelable 值对象 |
| `WorkerRequest` | `role`：`RoleKey`；`arguments`：该角色的 Parcelable 值对象；`name`：可空，顶层与子 Worker 均可命名（例如 `engine`、`audio`、`display:<containerId>`），全局唯一 |
| `SpawnedWorker` | `worker`：`WorkerRef`；`endpoint`：角色业务 Binder |
| `NamedWorker` | `info`：`WorkerInfo`；`launch`：`WorkerLaunch`；`endpoint`：角色业务 Binder，进程已死时为空 |
| `WorkerInfo` | `id`、`role`、`name`、`parent`、`component`、`state`、`pid`、`uid`、`exitCode`；未知或不适用的字段为空 |
| `SentryRole.Arguments` | `containerId`、`specJson`：字符串；`rootfs`：protobuf `Rootfs`；`bundlePath`：可空字符串 |
| `ExecutorRole.Arguments` | `nativeThreads`：有符号 32 位整数 |
| `EngineRole.Arguments` | 无字段 |
| `AudioRole.Arguments` | 无字段 |
| `DisplayRole.Arguments` | `containerId`、`socketDir`：字符串；`width`、`height`、`refreshMhz`、`scale` 等初始显示配置 |
| `WorkerDescription` | `launch`：`WorkerLaunch`；`instanceToken`：固定出生字符串；`pid`/`uid`：有符号 32 位整数 |
| `WorkerConnection` | `description`：`WorkerDescription`；`roleEndpoint`：标准 Android Binder 接口引用 |
| `WorkerRef` | `launch`：`WorkerLaunch`；`component`：组件名字符串；`instanceToken`：固定出生字符串；`IWorker` 管理引用 |

`SentryRole.Arguments.rootfs` 与 containerd `CreateTaskRequest.rootfs` 相同，描述由镜像层组成的根；非空时 spec 的 `root.path` 不使用，见[分层 rootfs](../kernel/assets-and-rootfs.md#分层-rootfs)。`bundlePath` 是 runsc 调用方读取配置的绝对目录，只作 `runsc state` 的元数据，不用于 Android 挂载；engine 的容器不设置它。

`RoleFactoryRegistry` 按 `RoleKey` 查已缓存的 `RoleFactory`；在进程创建/连接边界匹配参数类型。框架内部处理标准 Binder 传输，`Factory.asInterface` 将它适配为专属 AIDL 类型；业务代码不进行 role 字符串/裸 Binder 命令分派。

固定描述和原 Binder 用于生命周期匹配；PID/UID/出生令牌不作为恶意同 UID 代码的安全凭证。arguments 不包含资源 FD、Binder 或原生指针，资源由角色接口交付。参数快照的存储只属于 Supervisor，不要求 Role 懂 Room。

## 角色资源与结果

Role 从 Android `Context` 取得 `dataDir`；`ISentry.initialize` 不另传目录配置，executor 的创建通道是 Sentry 自己的 `IWorkerHost`。decorfs 在同一 Sentry 中初始化共享存储，文件属性按真实 inode 共享，不含容器分区身份。

| 类型 | 字段 / 用途 |
|---|---|
| `ExecutorBootstrap` | `contracts/proto/rosetta/hosted/executor.proto` 单源 PB 消息；以 `byte[]` 直传 `IExecutor.attach`，无 Java `Parcelable` 包装；[全部字段与类型](executor-channel.md#引导消息与就绪握手) |
| `ExecutorReady` | `contracts/proto/rosetta/hosted/executor.proto` 单源 PB 消息；以 `byte[]` 从 `IExecutor.attach` 直接返回，容量、PID/TID 在同源 schema 定义 |
| `SentryState` | `state`：`CREATING`/`CREATED`/`RUNNING`/`PAUSED`/`STOPPED`；`exitCode`；`pid`：Sentry 进程 PID |
| `ProcessList` | `contracts/proto/rosetta/hosted/bindings.proto` 单源 PB 消息；以 `ParcelCancellableContinuation<ParcelableSlz<byte[]>>` 传输 guest 进程快照；[字段与生命周期](native-bindings.md#批量方法) |
| `ExecutorUsageSnapshot` | `contracts/proto/rosetta/hosted/bindings.proto` 单源 PB 消息；以 `byte[]` 返回每个 executor 的 `WorkerId` 与阶段：`Active`/`Cleaning`/`Idle`/`Retiring` |
| `AssetFileResult` | `file`：APK 资源 FD 的副本，或 errno |

`ExecutorRole` 从 `Context` 读取 `codeCacheDir`，在构造 NDK Binder 服务端时经 UniFFI `createExecutorBinder` 直接传给执行端，再经 JNA `NdkBinderInterop.toJavaBinder`（`AIBinder_toJavaBinder`）翻转为 `IBinder`；它不进入 `WorkerLaunch`、`ExecutorBootstrap` PB 或 Binder 资源参数。

出生线程配置固定，专属 Bootstrap 不重配。`IExecutor` 由单一 `IExecutor.aidl` 经 `aidl --lang=ndk --min_sdk_version=29` 生成 C++ `BpExecutor`/`BnExecutor` 在 Go 与 Rust 之间直连：`createThread`/`startThread` 的 `sysmsgId` 以 AIDL `long`（`int64_t`）无损传输无符号 32 位共享栈 ID；`createThread` 返回有符号 32 位 TID，`startThread` 返回空状态。`memoryFile`/`control`/`kill`/`interrupt` 均经生成代码的 `ndk::ScopedFileDescriptor`（底层 `AParcel_{write,read}ParcelFileDescriptor`）传递。信号 FD 的绑定和所有权见[执行端信号 pipe](executor-channel.md#执行端信号-pipe)。

地址窗口容量只在 Sentry 的 Go 进程内协商：第一个 executor 报告的容量成为容器的逻辑上限，之后的 executor 必须覆盖它。executor 用量按需查询，不写 Room，不参加出生与认养授权。FD/Binder 不入启动快照或 DB，不传原生堆指针。
