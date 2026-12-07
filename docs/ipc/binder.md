# Binder 方法与数据类型

[文档目录](../README.md) · [Kotlin ↔ Go](native-bindings.md) · [Executor 引导](executor-bootstrap.md) · [术语表](../guide/glossary.md)

**AIDL 只承载低频的管理与引导：Worker 进程树、容器 Kernel 的控制、executor 引导。** guest 执行走原 systrap 共享内存，中断走[信号 pipe](executor-signals.md)，映射 FD 走 [D-Bus](executor-control.md)，持久缓存由执行端自己读写，Docker API 走 engine 自己的 socket，都不经过 Binder。

## 接口与调用方向

```mermaid
flowchart TB
    UI["App / 测试"] --> Sup["ISupervisor"]
    CLI["devtools runsc · gRPC server"] -->|"content read /attach"| Prov["DevToolsProvider<br/>:devtools 进程"]
    Prov --> Sup
    Prov -->|"IDevTools.attach"| Bridge["DevToolsRole<br/>:workerN 进程"]
    CLI <-->|"adb reverse / Attach"| Bridge
    Bridge --> Sup
    Sup --> Tree["WorkerTree"]
    Tree --> W["IWorker<br/>连接 / attachHost / children / trim / 自终止"]
    W --> C["WorkerConnection<br/>描述 + 角色业务 Binder"]
    C --> Eng["IEngine"]
    C --> S["ISentry"]
    C --> E["IExecutor"]
    C --> D["IDevTools"]
    Tree -.->|"每个 Worker 一个"| H["IWorkerHost<br/>本 Worker 的子进程与资源"]
    Bridge --> S
    UI --> S
```

| 接口 | 调用方向 | 方法与职责 |
|---|---|---|
| ISupervisor | App/Provider/测试 → Supervisor | 全部经 `oneway + AsyncReply<T>` 异步交接：`spawn(WorkerRequest)` → SpawnedWorker，创建顶层 Worker；`find(name)` → 可空 NamedWorker；`listWorkers()` → `List<WorkerInfo>`；`stopWorker(WorkerId)` 停止 Worker 及其后代并等待死亡后删除记录 |
| IWorkerHost | Worker → Supervisor | 全部经 `oneway + AsyncReply<T>` 异步交接：`spawn(WorkerRequest)` 创建本 Worker 的子进程；`stop(child)` 停止子进程树；`exited(code)` 记录退出码；`openAssetFd(name)` → AssetFileResult |
| IWorker | Supervisor → WorkerService | `connect()` → WorkerConnection、`attachHost(IWorkerHost)`（创建后与 Supervisor 重启后各一次）、`children()` → `List<WorkerRef>`、`trim()` 均经 `oneway + AsyncReply<T>` 异步交接；`oneway stop(expectedId)` 匹配出生 ID 后自终止，不等待回复 |
| ISentry | 父进程 / runsc 接入 → sentry | 阻塞/I/O/网络/cgroup/生命周期方法经 `oneway + AsyncReply<T>` 异步交接：`initialize()` → SentryState、`start`、`createSubcontainer`/`startSubcontainer`/`destroySubcontainer`、`pause`/`resume`、`checkpoint`/`restore`、`processes`/`memoryUsage`/`stats`、`readCgroupControl`/`writeCgroupControl`/`updatePidsLimit`、`connect`/`redirect`/`addNetworkInterface`/`removeNetworkInterface`/`addRoute`/`removeRoute`、`statPath`/`archivePath`/`extractToDir`、`exec` → `IExecSession`。瞬时内存查询、信号、trace 控制、监听订阅与非阻塞 `SharedByteStream` 建链保持同步（`Role.syncBinder`，零 `runBlocking`） |
| ISentryListener | sentry → 订阅者，oneway | `onExit(code)`，init 退出；订阅时已退出则立即通知 |
| IEngine | App/测试 → engine | 全部经 `oneway + AsyncReply<T>` 异步交接：`socketPath()` 返回 `docker.sock` 路径；`readConfig()` / `updateConfig(json)` 读写 `daemon.json` 并经 `SIGHUP` 触发 dockerd 热重载；`probeRegistry(target)` 由 engine 进程执行镜像源连通性探测（DNS/TCP/TLS/v2/auth/manifest 分步耗时 JSON）。Docker API 仍走 `docker.sock`，不经过 Binder |
| IExecutor | sentry → executor | `attach(ExecutorBootstrap, memoryFD, controlFD, killFD)` → `Envelope<ExecutorReady>` 经 `oneway + AsyncReply` 异步引导一次；热路径 `createThread(sysmsgId, interruptFD)` → tid 与 `startThread(sysmsgId)` 保持同步（`Role.syncBinder`） |
| IDisplay | App → `DisplayRole` | `attachSurface`、`detachSurface` 经 `oneway + AsyncReply<Unit>` 异步交接；`socketDirectory`、`state`、`registerListener`/`unregisterListener` 保持同步；缩放、视口、输入、剪贴板与 IME 保持 `oneway` 单向推送 |
| IAudio | App/调用方 → `AudioRole` | `socketPath()` 保持瞬时同步（`Role.syncBinder`） |
| IDevTools | `DevToolsProvider` → `DevToolsRole` | `attach(port, token, ISupervisor)` 经 `oneway + AsyncReply<Unit>` 在 `:workerN` 登记并启动认证 gRPC 会话 |

IWorker 只承载进程层的共同动作，不接受任意 role 字符串、JSON 命令或通用 execute。角色业务不堆入 IWorker；AIDL 不要求角色接口继承 IWorker。WorkerConnection 用共同传输结构携带业务 Binder，再由该 Factory.asInterface 适配专属接口；没有中央 endpoint 联合分支。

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

stop 放在共同 IWorker，不为每个角色复制进程退出协议；角色内部 close 为挂起函数，随后 WorkerService 终结自身。executor 的整进程退出不等待原生引擎 join，详见[最终退役](../workers/executor-pool.md#最终退役)。

executor 的 Sentry 绑定同时承担共享页回收前的死亡确认，停止不能提前释放它；原 Binder 死亡回调负责移除和解绑。等待期间不持有管理器锁或 Room 事务。

executor 只获得执行引导 FD、原 systrap 和 native D-Bus；它的 Role 不使用收到的 `IWorkerHost`，也不接收 ISupervisor 或注册 Binder。

OCI root/bind 由 Sentry 内的 decorfs 直接固定和挂载，不经过 Binder、挂载批次或独立文件进程。

Provider 在 `:devtools` 维护共享 `ISupervisor` 绑定并在失效时按 SDK 规则重绑，冷启动经 `AttachResult.need_supervisor` 通知 Mac 启动 FGS，随后通过 `IDevTools.attach` 把会话派发给 `:workerN` 内的 `DevToolsRole`，见[启动握手](runsc-control.md)。RunscEdge 的 gRPC 方向与全部消息见[CLI 接入](runsc-grpc.md)。Kotlin ↔ Go 的直接参数、批量 PB 和 JSON 例外见[原生参数边界](native-bindings.md)；PB 的数字 FD 只在同进程 FFI 交接，跨 Binder 使用 ParcelFileDescriptor。

## 协程异步交接（`AsyncReply<T>`）

阻塞、I/O、持锁或跨进程级联的 AIDL 方法不在 Binder 线程池内调用 `runBlocking`，统一通过 `framework/worker/runtime` 提供的泛型 `Parcelable` —— `com.github.rosetta.worker.parcel.AsyncReply<T>`（配合 `kotlin/Unit.aidl` 支持 `AsyncReply<Unit>`）以 `oneway` 方法完成 Kotlin 协程跨进程交接：

- **调用方零阻塞**：通过 `AsyncReply.await(target) { ... }`、`AsyncReply.awaitOrNull(target) { ... }`、`AsyncReply.awaitUnit(target) { ... }` 或 `AsyncReply.await(target, Stub::asInterface) { ... }` 传入 `AsyncReply<T>`。`FLAG_ONEWAY` 将 Parcel 写入内核缓冲后即刻挂起协程，无需切 `Dispatchers.IO`，并在调用前对目标 `IBinder` 挂接 `DeathRecipient`（远端死亡立即以 `DeadObjectException` 唤醒）。
- **服务端零 Binder 线程占用**：Stub 在 Binder 线程经 `reply.serve(scope, validateCaller, onRejected) { ... }`（Role 子类用 `Role.asyncBinder`）同步校验 `Binder.getCallingUid()`、对客户端回执通道挂接 `DeathRecipient`，随后派发至 `scope`（`Dispatchers.IO`）并向客户端回传轻量取消令牌 `IBinder`；Binder 线程在微秒级释放。
- **双向取消与资源零泄漏**：调用方协程取消或客户端崩溃会触发远端 `Job.cancel()` 穿透至 Room / `ServiceBinding` / `goasync.CancelHandle`。传入的 FD/`Surface` 由 `serve` 保证“要么进入协程体由其 `finally` 释放，要么执行一次 `onRejected` 立即释放”；返回的 `Parcelable` 统一以 `Parcelable.PARCELABLE_WRITE_RETURN_VALUE` 写出（自动关闭服务端副本），并在服务端取消前、客户端迟到交付与 `continuation.resume(..., onCancellation)` 三处兜底关闭 `Closeable`（含 `ParcelFileDescriptor`、`SharedByteStream`、`AssetFileResult`）。
- **异常保真与协程树隔离**：线协议还原常见运行时与 Binder 异常类型（`IllegalArgumentException`、`IllegalStateException`、`SecurityException`、`UnsupportedOperationException`、`NullPointerException`、`DeadObjectException`、`RemoteException`）；服务端自身退出引发的 `CancellationException` 映射为 `IllegalStateException`，不静默中止调用方的结构化并发作用域。同进程调用直通内存交付。

## 消息传输

AIDL 用 `Envelope<T>` 传递跨 Binder 的载荷，当前实际载荷都是生成的 Protobuf 消息。例如 `memoryUsage(full)` 返回 `Envelope<MemoryUsage>`，调用方通过 record 生成的 `payload()` 读取消息字段。类型上界只到 `Serializable`，`Envelope` 不含业务语义：消息的真实类型由 AIDL 的类型参数规定，结构与默认值由 `proto/` 中的 schema 定义，共用的 `CREATOR` 通过 `readSerializable()` 读回实际类型。跨 Binder 的载荷统一走这条通道，不为单次调用另加 parcelable 或手写 `Parcel` 读写。

`ISentry.cpuFeatures()` 和 `syscallCompatibility()` 返回 `Envelope<CpuFeatures>` 与 `Envelope<SyscallCompatibility>`。两项都可以在容器启动前查询。数据口径见 [CPU 特征与 syscall 表](runsc-grpc.md#cpu-特征与-syscall-表)。

`ISentry.createTrace()` 接收 `Envelope<TraceCreateRequest>`，`listTrace()` 返回 `Envelope<TraceSessionList>`；`traceMetadata()` 和 `streamTrace()` 返回由调用方关闭的 `SharedByteStream`。关闭流不删除会话，`deleteTrace()` 才结束会话。事件格式、Sentry 生命周期与丢弃规则见 [trace](runsc-grpc.md#trace)。

## 容器输出流

`ISentry.readFile()`、`dumpStacks()`、`profile()`、`metricMetadata()` 和 `exportMetrics()` 通过 AIDL 交付 `com.github.rosetta.worker.parcel.SharedByteStream`（位于 `framework/worker/runtime`），由调用方读取和关闭。协议和 FD 所有权见 [共享内存字节流](shared-byte-stream.md)。

## 容器连接

`ISentry.connect(network, address)` 返回 Unix socket 的 `ParcelFileDescriptor`：`tcp` 是双向流，调用方用 `shutdown(SHUT_WR)` 发送 EOF 后仍可读取响应；`udp` 是 `SOCK_SEQPACKET`，每条消息一个报文。Sentry 持有另一端并从容器的初始网络命名空间连接 `address`，关闭 FD 会回收转发。`redirect` 是反方向的转发。两者的行为与保存边界见[连接与转发](../runtime/kernel-capabilities.md#连接与转发)。

## 出生与连接

| 类型 | 字段与完整含义 |
|---|---|
| WorkerId | value：字符串，一次进程出生的唯一 ID |
| RoleKey | value：字符串，由 Role 实现声明的稳定 ID，不使用混淆类名 |
| WorkerLaunch | id：WorkerId；role：RoleKey；arguments：该角色的 Parcelable 值对象 |
| WorkerRequest | role：RoleKey；arguments：该角色的 Parcelable 值对象；name：可空，只用于顶层 Worker |
| SpawnedWorker | worker：WorkerRef；endpoint：角色业务 Binder |
| NamedWorker | info：WorkerInfo；launch：WorkerLaunch；endpoint：角色业务 Binder，进程已死时为空 |
| WorkerInfo | id、role、name、parent、component、state、pid、uid、exitCode；未知或不适用的字段为空 |
| SentryRole.Arguments | containerId、specJson：字符串；rootfs：protobuf `Rootfs`；bundlePath：可空字符串 |
| ExecutorRole.Arguments | nativeThreads：有符号 32 位整数 |
| EngineRole.Arguments | 无字段 |
| WorkerDescription | launch：WorkerLaunch；instanceToken：固定出生字符串；pid/uid：有符号 32 位整数 |
| WorkerConnection | description：WorkerDescription；roleEndpoint：标准 Android Binder 接口引用 |
| WorkerRef | launch：WorkerLaunch；component：组件名字符串；instanceToken：固定出生字符串；IWorker 管理引用 |

`SentryRole.Arguments.rootfs` 与 containerd `CreateTaskRequest.rootfs` 相同，描述由镜像层组成的根；非空时 spec 的 `root.path` 不使用，见[分层 rootfs](../runtime/rootfs.md#分层-rootfs)。`bundlePath` 是 runsc 调用方读取配置的绝对目录，只作 `runsc state` 的元数据，不用于 Android 挂载；engine 的容器不设置它。

RoleFactoryRegistry 按 RoleKey 查已缓存 Factory；在进程创建/连接边界匹配参数类型。框架内部处理标准 Binder 传输，Factory.asInterface 将它适配为专属 AIDL 类型；业务代码不进行 role 字符串/裸 Binder 命令分派。

固定描述和原 Binder 用于生命周期匹配；PID/UID/出生令牌不作为恶意同 UID 代码的安全凭证。arguments 不包含资源 FD、Binder 或原生指针，资源由角色接口交付。参数快照的存储只属于 Supervisor，不要求 Role 懂 Room。

## 角色资源与结果

Role 从 Context 取得 dataDir；`ISentry.initialize` 不另传目录配置，executor 的创建通道是 Sentry 自己的 `IWorkerHost`。decorfs 在同一 Sentry 中初始化共享存储，文件属性按真实 inode 共享，不含容器分区身份。

| 类型 | 字段 / 用途 |
|---|---|
| ExecutorBootstrap | configuration：原生成 ExecutorBootstrap PB 对象；只作 Parcelable 包装，不镜像消息字段；[全部字段与类型](executor-bootstrap.md) |
| ExecutorReady | metadata：原生成 ExecutorReady PB 对象；容量、PID/TID 在同源 schema 定义 |
| SentryState | state：CREATING/CREATED/RUNNING/PAUSED/STOPPED；exitCode；pid：Sentry 进程 PID |
| ProcessList | snapshot：原生成 ProcessList PB 对象，包含 guest 进程快照；[字段与生命周期](native-bindings.md#批量方法) |
| ExecutorUsageSnapshot | 每个 executor 的 WorkerId 与阶段：Active/Cleaning/Idle/Retiring |
| AssetFileResult | file：APK 资源 FD 的副本，或 errno |

ExecutorRole 从 Context 读取 code cache 目录，在本进程 UniFFI 初始化时直接传给执行端；它不进入 WorkerLaunch、ExecutorBootstrap PB 或 Binder 资源参数。

出生线程配置固定，专属 Bootstrap 不重配。createThread/startThread 的 sysmsgId 传输为有符号 64 位整数，取值限原无符号 32 位共享栈 ID；createThread 返回有符号 32 位 TID，startThread 返回 void。memory/control/kill/interrupt 均为 ParcelFileDescriptor。信号 FD 的绑定和所有权见[执行端信号](executor-signals.md)。

地址窗口容量只在 Sentry 的 Go 进程内协商：第一个 executor 报告的容量成为容器的逻辑上限，之后的 executor 必须覆盖它。executor 用量按需查询，不写 Room，不参加出生与认养授权。FD/Binder 不入启动快照或 DB，不传原生堆指针。
