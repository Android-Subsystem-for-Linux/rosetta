# 原生绑定边界（Kotlin ↔ Go / Rust）

[文档目录](../../README.md) · [Binder 协议](binder.md) · [Protobuf 生成](../../development/protobuf.md) · [术语表](../../guide/glossary.md)

Rosetta 在 Android 进程内部存在两类跨语言原生边界：**Kotlin ↔ Go**（`gomobile` + `goasync`，服务 `SentryRole` 与 `EngineRole`）与 **Kotlin ↔ Rust**（`UniFFI` 服务 `AudioRole` 与 `DisplayRole`；`ExecutorRole` 与 `SentryHostBinderAdapter` 经 JNA 直调 `libshim.so` C ABI 与 `libbinder_ndk.so` 完成 `AIBinder*` ↔ `IBinder` 端点桥接，运行时 `IExecutor` RPC 由 Sentry Go 与 Executor Rust 经单源 `IExecutor.aidl` 生成的 NDK `BpExecutor`/`BnExecutor` 直连）。共同原则是：

- 普通标量与固定小对象直接传强类型；
- 集合及跨 Go / Kotlin / Rust 三语言共享的结构使用 `contracts/proto/` 同源 Protobuf；
- 阻塞、I/O 与可取消长等待一律异步化为 Kotlin `suspend` 协程（Go 侧走 `goasync` + `context.Context`，Rust 侧走 `#[uniffi::export(async_runtime = "tokio")]`），不在调用或 Binder 线程内阻塞；
- OCI 配置与数据库参数快照继续保留 JSON。

```mermaid
flowchart TB
    Call["Kotlin 跨原生语言边界"] --> Go["Kotlin ↔ Go（gomobile）"] & Rust["Kotlin ↔ Rust（UniFFI 0.33 / JNA + NDK Binder）"]
    subgraph GoSide["Go 边界契约（SentryRole · EngineRole）"]
        GoDirect["标量与不可变快照对象<br/>+ OCI JSON 原文"]
        GoPB["contracts/proto 单源 PB bytes<br/>+ goasync 双向 suspend 协程"]
    end
    subgraph RustSide["Rust 边界契约（Executor · Audio · Display）"]
        NdkB["JNA + AIDL NDK Binder（shim）<br/>ExecutorRole 构造 IBinder；BpExecutor ↔ cxx.rs BnExecutor 直连"]
        AsyncU["Tokio 异步 UniFFI（audio / display）<br/>suspend 控制与事件流"]
    end
    Go --> GoDirect & GoPB
    Rust --> NdkB & AsyncU
```

---

## Kotlin ↔ Go（`gomobile` + `goasync`）

锁定的 gomobile 支持标量、`[]byte`、已绑定包中的命名对象指针和接口；不支持 `[]string`、结构切片、整数切片或 map。对象字段逐个 getter 会跨 JNI；集合不采用 `Len/Get` 逐项取值。PB 生成类型不直接暴露给 gobind。

### 双向异步与协程契约

阻塞、I/O、跨进程 Binder 与长等待方法不占住 JNI/Go 线程，统一按结构约定为 `*Async(..., cb *Completion) goasync.CancelHandle`：

| 方向 | Go 侧原语（`runtime/core/sentry/pkg/hosted/goasync`） | `gobind-bazel` 生成的 Kotlin 侧产物 | 取消与异常语义 |
|---|---|---|---|
| Kotlin → Go | `Run` / `RunVoid` / `RunInt64` / `RunString` / `RunBytes` 派生 `context.Context` 并在 goroutine 内执行（带 panic 恢复） | `<Pkg>Async.kt` 去掉 `Async` 后缀与 `cb` 生成 `suspend fun`（如 `sentryBoot`、`engineStart`、`Sentry_.waitDone`、`Daemon.probeRegistry`、`ExecSession.waitExit`） | 协程取消触发 `CancelHandle.cancel()` 取消 Go `ctx`；`canceled=true` 映射 `CancellationException`，业务错误映射 `GoException`（由 `AsyncReply` / `Role.syncBinder` 转为 Binder 可序列化的 `IllegalStateException`） |
| Go → Kotlin | `Await` / `AwaitVoid` / `AwaitInt64` / `AwaitString` / `AwaitBytes` 等待回调；`ctx` 取消时调用 `CancelHandle.Cancel()` 并等待宿主回调结束 | `Suspend<Iface>.kt` 生成 `interface Suspend<Iface>` 与 `toGobind(scope)` 适配器（如 `SuspendSentryHostProxy`、`SuspendSpawnedExecutor`、`SuspendHost`） | `launchGobindProxy` 以 `CoroutineStart.UNDISPATCHED` 启动，保证 `ParcelFileDescriptor.adoptFd` 与 `try/finally` 在即时取消时仍确定性关闭 FD；`Await` 等 Kotlin `finally` 完成后再返回以防借用 FD 提前关闭 |

安全不变量（由 `goasync_test` 回归守护）：

- **`[]byte` 临时借用防 UAF**：gomobile 对所有 Java → Go 的 `[]byte` 入参采用 `modeTransient`（`GetByteArrayElements` 零拷贝），Go 方法一旦返回 C 侧立即 `ReleaseByteArrayElements`。因此所有 Kotlin → Go 的 `*Async(..., data []byte, ...)` 必须在起 goroutine 前同步 `bytes.Clone(data)`，`goasync` 的 `BytesCompletion.Resolve(value []byte)` 同样在发往 channel 前先 `bytes.Clone(value)`。
- **跨 JNI 接口值必须可哈希**：gomobile 的 `seq.ToRefNum` 以 `map[any]int32` 索引所有跨边界 Go 对象，含函数字段的 `CancelHandle` 与 `*Completion` 实现一律使用指针接收者。
- **热路径与瞬时操作保持同步**：`State` / `SwapHost` / `ExecutorUsage` / `SetLogLevel`、`Signal` / `SignalForeground`、`SocketPath` / `ContainerExited`、`ReadDir` 以及仅做非阻塞通道建链的 `SharedByteStream` 启动方法保持同步（`CreateThread` / `StartThread` 由 Sentry Go 经 NDK `libbinder_ndk.so` 直连 Executor Rust，不再经过 Kotlin/gomobile）。`OpenAssetFDAsync` 经 `goasync.AwaitInt64` 接入 `IWorkerHost.openAssetFd` 的 `AsyncReply`，避免冷打开 APK 资产时阻塞 `:supervisor` Binder 线程。

### 直接类型化的方法

#### `SentryBootAsync`

| 参数 | Go 类型 / Kotlin 类型 | 含义 |
|---|---|---|
| `containerID` | `string` / `String` | 容器生命周期身份；不作为文件属性的分区键 |
| `dataDir` | `string` / `String` | Role 从 `Context` 取得的 App 数据目录；decorfs 在其下定位 `filesystem/` |
| `specJSON` | `string` / `String` | 原始 OCI 配置；保留 JSON |
| `rootfs` | `[]byte` / `ByteArray` | 编码的 hosted `Rootfs`（Go 入口同步 `bytes.Clone` 后进入异步引导） |
| `session` | `proxy.SentryHostProxy` / `SuspendSentryHostProxy.toGobind(scope)` | 包装本 Worker 的 `IWorkerHost`：`SpawnExecutorAsync`（异步创建 executor 并保留 `WorkerRef` 绑定，返回的 `SpawnedExecutor` 提供 `TakeBinder` 一次性移交 NDK `AIBinder*` 指针、`DetachAsync` 异步等待原 executor 进程 Binder 死亡、`AbortAsync` 在 `KillReceiver` 未武装前先调 `IWorkerHost.stop` 再等待死亡）、APK 资源 FD、报告 init 退出；Supervisor 重启认养后经 `SwapHost` 换成新的 host |
| 返回结果 | `*sentry.Sentry`（经 `SentryCompletion`）/ `suspend fun sentryBoot(...): Sentry_` | 已创建的 Go 角色对象 |

一次调用传入以上参数，不包一层 JSON 或 PB。OCI root/bind 由 Sentry 在 `boot.New` 和 `Runtime.Stage` 内转换为 decorfs `MountOptions`、`PreparedMount` 并固定宿主引用；没有 GoferBoot、`attachMounts`、mount socketpair 或跨语言挂载 FD 批次。目录契约见 [decorfs](../storage/overview.md)。

#### `Sentry.State`

无参数，返回 `*StateSnapshot, error`。快照只暴露读取方法，不提供 setter：

| 读取方法 | Go 类型 / Kotlin 类型 | 含义 |
|---|---|---|
| `Status()` | `int64` / `Long` | `hostedpb.ContainerStatus` 枚举的数值；Kotlin 用生成的 `ContainerStatus.forNumber` 映射为 `SentryState` 状态 |
| `ExitCode()` | `int64` / `Long` | guest 退出码 |

一次 `State` 生成独立快照，`status` 与 `exitCode` 在同一锁内取得。Kotlin 只读此快照构造 `SentryState`，不重新读取实时状态。

#### Sentry cgroup 控制与输出

- `ReadCgroupControl(controller, groupPath, name)` 返回字符串；`WriteCgroupControl(controller, groupPath, name, value)` 的附加参数也是字符串；`UpdatePidsLimit(limit)` 接受 `int64`。参数语义见 [cgroup 控制](../kernel/capabilities.md#cgroup-控制)。
- `ReadFile()`、`DumpStacks()`、`Profile()`、`MetricMetadata()` 和 `ExportMetrics()` 返回消费端的 `StreamDescriptors`。`Profile()` 接收 `ProfileRequest` 的 Protobuf bytes，`ExportMetrics()` 接收前缀和过滤表达式。Kotlin 使用 `adoptFd` 取得两个 FD 的所有权并构造 [`SharedByteStream`](binder.md#共享内存字节流sharedbytestream)。`SetLogLevel(level)` 通过单个整数改变 Sentry 日志级别。
- `ConnectAsync(network, address, cb)`（Kotlin 扩展 `suspend fun connect(network, address): Long`）的两个参数都是字符串，返回 Unix socket 的 FD。Sentry 连上目的地址后才交付 FD（调用方中途取消则立即关闭已建 FD），Kotlin 通过 `adoptFd` 转交给 [Binder 调用方](binder.md#容器连接)。`Redirect(network, guestAddress, hostAddress)` 同样取字符串地址，容器启动前调用时由 Sentry 记下，与加入网卡的变更一起在内核创建时生效。

#### `EngineStartAsync`

`bind.EngineStartAsync`（Kotlin 顶层 `suspend fun engineStart(...)`）在 engine Worker 进程启动 dockerd，见[容器引擎](../engine/overview.md)。

| 参数 | Go 类型 / Kotlin 类型 | 含义 |
|---|---|---|
| `root` | `string` / `String` | engine 的状态目录 `<dataDir>/engine` |
| `dataDir` | `string` / `String` | App 数据目录；解层器经 decorfs 写入与 Sentry 共用的 `filesystem/` |
| `apiSocket` | `string` / `String` | [Docker API 隧道](../engine/overview.md#docker-api)的抽象 socket 名 |
| `platformList` | `string` / `String` | 逗号分隔的 OCI 平台，如 `linux/arm64,linux/amd64`；gomobile 不支持 `[]string` |
| `host` | `engine.Host` / `SuspendHost.toGobind(scope)` | `EngineContainerHost` 实现 `SuspendHost`，把 containerd task 映射到子 Sentry 的 `ISentry` |
| 返回结果 | `*engine.Daemon`（经 `DaemonCompletion`）/ `Daemon` | `StopAsync` 关闭 dockerd；`ContainerExited(containerID, code)` 同步报告 init 进程退出；`SocketPath()` 同步返回 `docker.sock` 路径；`ReadConfigAsync` / `UpdateConfigAsync(json)` 读写并 `SIGHUP` 热重载 `daemon.json`；`ProbeRegistryAsync(target)` 可取消地返回镜像源分步探测 JSON |

`engine.Host` 中除 `Signal` / `SignalForeground` 保持同步外，其余跨进程 Binder RPC 均为 `*Async(..., cb) goasync.CancelHandle`（Kotlin 侧实现生成的 `SuspendHost` 接口，由 `EngineContainerHost` 直接经 `AsyncReply.await*` 非阻塞发起并在挂起前同步接管所有传入 FD），Go 侧经 `goasync.Await*` 接入 containerd task `ctx`：

| 方法 | 参数与结果 |
|---|---|
| `CreateAsync` | `containerID`、`sandboxID`（空表示新建 Sentry；非空表示加入该容器所在 Sentry 共享网络栈）、`pidTargetID` / `ipcTargetID`（可选，同 Sentry 内共享 PID/IPC 命名空间的目标容器 ID）、`specJSON`（task 的 OCI spec 与[引擎 annotation](../engine/overview.md#容器网络)）、`rootfs`（编码的 hosted `Rootfs`）；返回 Sentry PID |
| `StartAsync` / `RestoreAsync` | `containerID` 与 stdin/stdout/stderr 三个 FD（`int64`），FD 归 Kotlin，用 `adoptFd` 同步接管；`RestoreAsync` 另传 checkpoint 目录路径，调用 `ISentry.restore`；均返回 Sentry PID |
| `Signal` / `SignalForeground`（同步） | `containerID`、`signal`、`all`（`Signal` 是否发给全部进程；`SignalForeground` 发给控制终端前台进程组） |
| `PauseAsync` / `ResumeAsync` / `CheckpointAsync` / `DeleteAsync` | `containerID`；`CheckpointAsync` 另传目录路径与 `leaveRunning`，转发 `ISentry.checkpoint` |
| `WriteCgroupControlAsync` | `containerID`、`controller`、`groupPath`、`name`、`value`，转发 `ISentry.writeCgroupControl` |
| `AddNetworkInterfaceAsync` | `containerID`、`link`（`int64` FD，归 Kotlin）、`config`（编码的 hosted `NetworkInterface`），转发 [`ISentry.addNetworkInterface`](../kernel/capabilities.md#加入的网卡) |
| `RemoveNetworkInterfaceAsync` | `containerID`、网卡名 |
| `AddRouteAsync` / `RemoveRouteAsync` | `containerID`、`route`（编码的 hosted `Route`） |
| `ConnectAsync` | `containerID`、`network`、`address`，转发 [`ISentry.connect`](../kernel/capabilities.md#连接与转发)；返回的 socket FD 由 Kotlin `detachFd` 交给 Go |
| `RedirectAsync` | `containerID`、`network`、`guestAddress`、`hostAddress`，转发 `ISentry.redirect` |
| `ExecAsync` | `containerID`、`request`（编码的 hosted `ExecRequest`）、三个 stdio FD（归 Kotlin）与 Go 实现的 `ExecSessionListener`；直传 `ISentry.exec`，返回 Kotlin 实现的 `ExecSession`（`Signal`、`SignalForeground`），退出码经监听者的 `OnExit` 回到 Go |
| `ProcessesAsync` / `StatsAsync` | `containerID`；返回 `ISentry.processes()` 的 `ProcessList` 与 `stats()` 的 `ContainerStats` 编码 |
| `StatPathAsync` / `ArchivePathAsync` / `ExtractToDirAsync` | `containerID`、容器内路径；`ArchivePathAsync` 传输出管道 FD、`ExtractToDirAsync` 传编码 `ExtractOptions` 与输入管道 FD（均归 Kotlin，用 `adoptFd` 同步接管）；转发 `ISentry.statPath`/`archivePath`/`extractToDir`，返回编码 `PathStat` 或 `FileOpResult` |

### 批量方法

消息定义在 `contracts/proto/rosetta/hosted/bindings.proto` 与 `contracts/proto/rosetta/hosted/trace.proto`。生成的 Go/JVM 类型定义字段，业务不另写 JSON 键或镜像 DTO。

| 方法 | 参数 | 返回结果 | 调用方向 |
|---|---|---|---|
| `Sentry.CreateSubcontainerAsync` / `StartSubcontainerAsync` / `WaitSubcontainerAsync` / `DestroySubcontainerAsync` | `CreateSubcontainerAsync` 取 `containerID`、`specJSON`、编码 `Rootfs`、`pidTargetID`、`ipcTargetID`；`StartSubcontainerAsync` 取 `containerID` 与三个 stdio FD（`int64`）；`WaitSubcontainerAsync` / `DestroySubcontainerAsync` 取 `containerID` | `VoidCompletion`（`WaitSubcontainerAsync` 为 `Int64Completion` 退出码） | sentry Kotlin → Go（`suspend`） |
| `Sentry.ExecAsync` | `containerID`：`string`；`request`：`[]byte`，编码 `ExecRequest`；`stdinFD`/`stdoutFD`/`stderrFD`：各 `int64` | `ExecSessionCompletion`（`*ExecSession`，经 `WaitExitAsync` 挂起等待退出码） | sentry Kotlin → Go（`suspend`） |
| `Sentry.CreateTrace` / `ListTrace` | 创建参数编码 `TraceCreateRequest`；枚举无参数 | 创建返回 `error`；枚举返回编码 `TraceSessionList` 的 `[]byte` 与 `error` | sentry Kotlin → Go（同步） |
| `Sentry.ExecutorUsage` | 无 | `[]byte`，编码 `ExecutorUsageSnapshot`；`error` | sentry Kotlin → Go（同步） |
| `Sentry.ProcessesAsync` | `containerID`：`string` | `BytesCompletion`，编码 `ProcessList` | sentry Kotlin → Go（`suspend`） |
| `Sentry.MemoryUsageAsync` | `full`：`bool` | `BytesCompletion`，编码 `MemoryUsage` | sentry Kotlin → Go（`suspend`） |
| `Sentry.StatsAsync` | `containerID`：`string` | `BytesCompletion`，编码 `ContainerStats` | sentry Kotlin → Go（`suspend`） |
| `Sentry.CPUFeatures` | 无 | `[]byte`，编码 `CpuFeatures`，或返回 `error` | sentry Kotlin → Go（同步） |
| `Sentry.SyscallCompatibility` | `os` 和 `arch`，均为字符串 | `[]byte`，编码 `SyscallCompatibility`，或返回 `error` | sentry Kotlin → Go（同步） |
| `Sentry.AddNetworkInterface` | `config`：`[]byte`，编码 `NetworkInterface`；`link`：`int64`，FD 由 Kotlin `detachFd` 交给 Go | `error`；出错时 Go 已关闭 `link` | sentry Kotlin → Go（同步） |
| `Sentry.RemoveNetworkInterface` | `name`：`string` | `error` | sentry Kotlin → Go（同步） |
| `Sentry.AddRoute` / `RemoveRoute` | `[]byte`，编码 `Route` | `error` | sentry Kotlin → Go（同步） |
| `Sentry.StatPathAsync` | `containerID`、`path`：`string` | `BytesCompletion`，编码 `PathStat` | sentry Kotlin → Go（`suspend`） |
| `Sentry.ArchivePathAsync` | `containerID`、`path`：`string`；`outputFD`：`int64`（由 Kotlin `detachFd` 交给 Go） | `BytesCompletion`，编码 `FileOpResult` | sentry Kotlin → Go（`suspend`） |
| `Sentry.ExtractToDirAsync` | `containerID`、`path`：`string`；`options`：`[]byte`，编码 `ExtractOptions`；`inputFD`：`int64`（由 Kotlin `detachFd` 交给 Go） | `BytesCompletion`，编码 `FileOpResult` | sentry Kotlin → Go（`suspend`） |

`[]byte` 在 Kotlin 对应 `ByteArray`，不保证零拷贝。Java → Go 入参在 gomobile 中以 `modeTransient` 借用，方法返回即释放；异步方法与 `BytesCompletion.Resolve` 均在返回前同步 `bytes.Clone`。PB 解析/编码失败通过 `Reject` / `GoException` 传播。

| 消息 | 字段 | Protobuf 类型 | 含义 |
|---|---|---|---|
| `ExecRequest` | `overrides` 或 `process_json` | `oneof`：`ExecOverrides`、`string` | 二选一：命令行选项修改容器 OCI process 的副本，或给出完整 OCI runtime-spec Process（JSON） |
| `ExecOverrides` | `argv` / `cwd` / `env` | `repeated string` / `string` / `repeated string` | exec 参数列表、guest 绝对工作目录和覆盖的环境变量 |
| `ProcessList` | `processes` | `repeated ProcessInfo` | 按 guest PID 排序的进程快照 |
| `ProcessInfo` | `uid`、`pid`、`ppid`、`pgid`、`c`、`tty`、`stime`、`time`、`cmd` | 数值与字符串 | gVisor 计算的进程信息快照 |
| `MemoryUsage` | `unknown`、`system`、`anonymous`、`page_cache`、`mapped`、`tmpfs`、`ramdiskfs`、`total` | `uint64` | [gVisor 内存用量](../kernel/memory.md#容器内存用量)，以字节计 |
| `ContainerStats` | `cpu_usage_nanos`、`memory_usage_bytes`、`pids_current`、`network_interfaces` | `uint64` 与列表 | [容器采样](../devtools/overview.md#events)的 CPU 纳秒、内存字节、任务数与网卡计数 |
| `NetworkInterface` | `name`、`mac`、`mtu`、`addresses` | 字符串、`bytes`、`uint32`、CIDR 列表 | [加入的网卡](../kernel/capabilities.md#加入的网卡)参数 |
| `Route` | `destination`、`gateway`、`interface` | `string` | CIDR 目的地址、可空网关与经过的网卡名 |
| `ExecutorUsageSnapshot` | `executors` | `repeated ExecutorUsageEntry` | 一次管理快照；空列表合法 |
| `ExecutorUsageEntry` | `worker_id`、`phase` | `string`、`ExecutorPhase` enum | `ACTIVE`、`CLEANING`、`IDLE`、`RETIRING`；`UNSPECIFIED`/未知值报错 |

`Exec` 的 gRPC、Engine `Host.ExecAsync` 与 `ISentry.exec` 共用 `ExecRequest`，Binder 以原始 `byte[]` 直传（Kotlin 调用方经 `SentryClient.exec` 封装）。`Processes` 只接受运行或暂停中的容器，直接复用 gVisor `control.Processes`，不暂停 guest，持 Runtime 控制锁取得独立快照后释放锁再编码。

### 日志与 JSON 保留边界

Android 侧 Go 日志统一经 `runtime/core/sentry/pkg/logcat` 调用 `liblog` 的 `__android_log_write`：Sentry 标签 `Sentry`（Debug/Info/Warning 对应 D/I/W），engine 的 dockerd 标签 `dockerd`（按 logrus 级别映射），不需要 Kotlin 回调或额外日志库。Go panic 仍走 gomobile 的 stderr 错误通道。

| 场景 | JSON 用途 |
|---|---|
| `config.json` / `SentryRole.Arguments.specJson` | OCI 配置输入，原始 JSON 字符串到 Go 解析 |
| `SentryRole.Arguments.rootfs` | protobuf `Rootfs`；角色参数 JSON 里存为 Base64，经 `bind.SentryBootAsync` 以 protobuf 字节交给 Go |
| `RoleFactory` `KSerializer` / `WorkerStore.arguments_json` | 角色参数用 `kotlinx.serialization` 编解码；Sentry 参数里的 OCI 配置保存原文 |
| `runsc state` / `list` 的 stdout | CLI 的 JSON 或文本输出经 gRPC bytes 原样返回，不作内部参数容器 |

rootfs 是调用方事先准备的[执行输入](../kernel/assets-and-rootfs.md)。decorfs 只接受通用 OCI 挂载输入；绑定层不安装程序、不读取 App 示例资源，也不提供 rootfs 内容准备接口。

---

## Kotlin ↔ Rust（`UniFFI`）

执行端、音频与显示三个原生 Rust 运行时库统一通过 Bazel 驱动 `uniffi-bindgen` 在输出树生成 Kotlin 绑定；JNA 仅用于直接调用 Android NDK C 库（如 `NdkBinderInterop` 经 JNA `Library.OPTION_ALLOW_OBJECTS` + `JNIEnv.CURRENT` 调用系统 `libbinder_ndk.so` 的 `AIBinder_toJavaBinder` / `AIBinder_fromJavaBinder` / `AIBinder_decStrong`，`DisplayRole` 调用 `libandroid.so`），Go 与 Rust 两侧均不导出自定义 JNI 符号。运行时 `IExecutor` RPC 由 Sentry Go（cgo `BpExecutor`）与 Executor Rust（`cxx.rs` `BnExecutor`）直连：

| 原生库与所属角色 | 导出模式 | 主要对象与方法 | 所有权与线程模型 |
|---|---|---|---|
| `runtime/core/shim`（`ExecutorRole`） | UniFFI + AIDL NDK Binder（`libbinder_ndk.so` + `cxx.rs`） | UniFFI `create_executor_binder(maxThreads, trustedUid, cacheDir)` → `+1` `AIBinder*`（`ULong`）；`BnExecutor` 承载 `attach` / `createThread` / `startThread` | Kotlin 在 `ExecutorRole` 构造 `endpoint` 时经 UniFFI 调 `createExecutorBinder`，再经 JNA `NdkBinderInterop.toJavaBinder`（`libbinder_ndk.so` `AIBinder_toJavaBinder` + `AIBinder_decStrong`）转为 `IBinder`；Sentry 侧经 JNA `NdkBinderInterop.fromJavaBinder` 转 `+1` `AIBinder*` 交由 Go `BpExecutor` 独占接管。Rust 经 `dup_borrowed`（`F_DUPFD_CLOEXEC`）接管独立 `OwnedFd`，任何失败路径均确定性关闭；`createThread`/`startThread` 经 NDK Binder 同步直达 |
| `runtime/audio/native`（`AudioRole`） | Tokio 异步 UniFFI（`#[uniffi::export(async_runtime = "tokio")]`） | `AudioServer`：`open(path)`、`nextActivity()`、`setFocus(FocusMode)`、`shutdown()` | `open`/`setFocus`/`shutdown` 经 `tokio::task::spawn_blocking` 与 `tokio::sync::Mutex` 串行进入 PulseAudio 主循环，不阻塞 Kotlin 协程；`AudioSession` 协程循环拉取 `nextActivity()` 驱动 Android AudioFocus 状态机，详见[音频子系统](../media/audio.md) |
| `runtime/display/native`（`DisplayRole`） | Tokio 异步 UniFFI + 少量同步/单向推送 | `NativeDisplaySession`：`open(...)`、`attachWindow(nativeWindow, w, h, ...)`、`detachWindow()`、`nextEvent()`、`nextVideoCommand()`、`pushInput*`、`setViewport`、`close()` | 窗口附着/分离异步投递到 `rosetta-vsync` 线程并挂起等待 `oneshot` 回执；Wayland 事件（就绪、窗口数、剪贴板、指针锁定、IME、防休眠）与视频解码命令经 `mpsc` 通道以 `suspend` 拉取回传 Kotlin；输入与视口变更走非阻塞无锁/短锁入队，详见[显示与图形架构](../media/architecture.md) |

Rust 原生库在加载时均初始化 Android logcat 后端，日志直接写 logcat，不经回调回传 Kotlin。UniFFI 边界错误通过 `#[derive(uniffi::Error)]` 映射为强类型 Kotlin 异常，NDK Binder 边界通过 `ndk::ScopedAStatus`（`EX_SECURITY` / `EX_ILLEGAL_ARGUMENT` / `EX_ILLEGAL_STATE`）回传明确状态与消息。
