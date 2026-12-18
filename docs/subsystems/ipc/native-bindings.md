# 原生绑定边界与 Protobuf 契约

[文档目录](../../README.md) · [Binder 协议](binder.md) · [Executor 通道](executor-channel.md) · [术语表](../../guide/glossary.md)

**Rosetta 在 Android 进程内按职责使用三套跨语言原生边界：`gomobile + goasync`（Kotlin ↔ Go）、`UniFFI 0.33 + Tokio`（Kotlin ↔ Rust）与 `AIDL NDK Binder`（Sentry Go ↔ Executor Rust 直连），所有跨语言复合消息统一由 `contracts/proto/` 单源生成。**

共同边界原则：
- 普通标量与固定小对象直接传强类型；
- 跨 Go / Kotlin / Rust / Python 共享的集合与结构使用 `contracts/proto/` 同源 Protobuf 编码字节，不手写镜像 DTO；
- 阻塞、I/O 与可取消长等待一律异步化为 Kotlin `suspend` 协程，不在调用或 Binder 线程内阻塞；
- OCI `config.json` 与 Room 参数快照继续保留 JSON。

| 边界方案 | 服务工种 / 场景 | 异步与取消模型 | FD 与载荷策略 |
|---|---|---|---|
| `gomobile + goasync` | `SentryTrade`、`EngineTrade`（Kotlin ↔ Go） | `*Async(..., cb) goasync.CancelHandle` 生成双向 `suspend`；取消穿透 Go `context.Context` | 标量/OCI JSON 直传；集合走 `contracts/proto/` `[]byte`（入口同步 `bytes.Clone`）；FD 经 `int64` + `adoptFd`/`detachFd` 显式移交 |
| `UniFFI 0.33 + Tokio` | `AudioTrade`、`DisplayTrade`、`ExecutorTrade` 引导（Kotlin ↔ Rust） | `#[uniffi::export(async_runtime = "tokio")]` 暴露 `suspend` 控制与 `mpsc` 事件流 | 强类型 record/enum 传参；`ExecutorTrade` 经 UniFFI `createExecutorBinder` 取 `+1` `AIBinder*`，再经 `//framework/compat/jna` 的 `LibBinderNdk` 转为 `IBinder` |
| `AIDL NDK Binder` | Sentry Go → Executor Rust（`IExecutor`） | 同步 NDK 事务承载 `attach` / `createThread` / `startThread` / `filesUpdated`，`oneway` 承载 `setProcessName`，不经过 Kotlin/JVM | 单源 `IExecutor.aidl` / `ExecutorAttachResult.aidl` 生成 C++ `Bp`/`Bn` 绑定；`ExecutorBootstrap` / `ExecutorReady` / `FilesUpdate` 走 PB bytes，入参 FD 经 `BorrowedScopedFd`/`BorrowedScopedFdVector` + `dup_borrowed` 交接，`attach` 返回的 `/proc/self/{fd,limits}` FD 由 `ScopedFileDescriptor` 移交后自动关闭本地副本 |

```mermaid
flowchart TB
    Call["Kotlin 跨原生语言边界"] --> Go["Kotlin ↔ Go<br/>（gomobile + goasync）"] & Rust["Kotlin ↔ Rust<br/>（UniFFI 0.33 / JNA + NDK Binder）"]
    subgraph GoSide["Go 边界（SentryTrade · EngineTrade）"]
        GoDirect["标量 · 快照对象 · OCI JSON 原文"]
        GoPB["contracts/proto 单源 PB bytes<br/>双向 suspend 协程"]
    end
    subgraph RustSide["Rust 边界（Executor · Audio · Display）"]
        NdkB["ExecutorTrade：UniFFI createExecutorBinder<br/>+ JNA libbinder_ndk.so 桥接；Go BpExecutor ↔ Rust BnExecutor 直连"]
        AsyncU["Audio / Display：Tokio 异步 UniFFI<br/>suspend 控制与事件流"]
    end
    Go --> GoDirect & GoPB
    Rust --> NdkB & AsyncU
```

---

## Kotlin ↔ Go（`gomobile` + `goasync`）

锁定的 gomobile 支持标量、`[]byte`、已绑定包中的命名对象指针和接口，不支持 `[]string`、结构切片、整数切片或 map。对象字段逐个 getter 会跨 JNI，集合不采用 `Len/Get` 逐项取值，PB 生成类型也不直接暴露给 gobind。

### 双向异步与协程契约

阻塞、I/O、跨进程 Binder 与长等待方法统一按 `*Async(..., cb *Completion) goasync.CancelHandle` 约定生成 `suspend` 绑定，不占住 JNI 或 Go 线程：

| 方向 | Go 侧原语（`runtime/core/sentry/pkg/hosted/goasync`） | `gobind-bazel` 生成的 Kotlin 产物 | 取消与异常语义 |
|---|---|---|---|
| Kotlin → Go | `Run` / `RunVoid` / `RunInt64` / `RunString` / `RunBytes` 派生 `context.Context` 并在 goroutine 内执行（带 panic 恢复） | `<Pkg>Async.kt` 去掉 `Async` 后缀与 `cb` 生成 `suspend fun`（如 `sentryBoot`、`engineStart`、`Sentry_.waitDone`、`Daemon.probeRegistry`、`ExecSession.waitExit`） | 协程取消触发 `CancelHandle.cancel()` 取消 Go `ctx`；`canceled=true` 映射 `CancellationException`，业务错误映射 `GoException`（由 `BinderRpc` 转为 Binder 可序列化的 `IllegalStateException`） |
| Go → Kotlin | `Await` / `AwaitVoid` / `AwaitInt64` / `AwaitString` / `AwaitBytes` 等待回调；`ctx` 取消时调用 `CancelHandle.Cancel()` 并等待宿主回调结束 | `Suspend<Iface>.kt` 生成 `interface Suspend<Iface>` 与 `toGobind(scope)` 适配器（如 `SuspendSentryHostProxy`、`SuspendSpawnedExecutor`、`SuspendHost`） | `launchGobindProxy` 以 `CoroutineStart.UNDISPATCHED` 启动，保证 `ParcelFileDescriptor.adoptFd` 与 `try/finally` 在即时取消时仍确定性关闭 FD；`Await` 等 Kotlin `finally` 完成后再返回以防借用 FD 提前关闭 |

安全不变量（由 `goasync_test` 回归守护）：

- **`[]byte` 临时借用防 UAF**：gomobile 对所有 Java → Go 的 `[]byte` 入参采用 `modeTransient`（`GetByteArrayElements` 零拷贝），Go 方法返回时 C 侧立即 `ReleaseByteArrayElements`。所有 Kotlin → Go 的 `*Async(..., data []byte, ...)` 必须在起 goroutine 前同步 `bytes.Clone(data)`，`BytesCompletion.Resolve` 同样在发往 channel 前先 `bytes.Clone`。
- **跨 JNI 接口值必须可哈希**：gomobile 的 `seq.ToRefNum` 以 `map[any]int32` 索引所有跨边界 Go 对象，含函数字段的 `CancelHandle` 与 `*Completion` 实现一律使用指针接收者。
- **热路径与瞬时操作保持同步**：`State`、`SwapHost`、`ExecutorUsage`、`SetLogLevel`、`Signal`、`SignalForeground`、`SocketPath`、`ContainerExited` 以及仅做非阻塞建链的 `SharedReadableChannel` 启动方法保持同步；`CreateThread`/`StartThread` 由 Sentry Go 经 NDK `libbinder_ndk.so` 直连 Executor Rust，不经 Kotlin。`OpenAssetFDAsync` 经 `goasync.AwaitInt64` 接入 `EmployeeHost.openAssetFd`，避免冷打开 APK `mnt.erofs` 资产时阻塞 `:boss` Binder 线程。

### 入口与工种方法契约

#### `SentryBootAsync` 与 `Sentry`

`bind.SentryBootAsync`（Kotlin `suspend fun sentryBoot(...)`）一次传入 `containerID`、`dataDir`（decorfs 在其下定位 `filesystem/`）、原始 OCI `specJSON`、编码后的 `Rootfs` bytes（Go 入口同步 `bytes.Clone`）与 `SuspendSentryHostProxy`（包装本 Employee 的 `EmployeeHost`：`SpawnExecutorAsync` 返回的 `SpawnedExecutor` 提供 `TakeBinder` 一次性移交 NDK `AIBinder*`、`DetachAsync` 等待死亡、`AbortAsync` 先调 `stop` 再等死亡；Boss 重启认养后经 `SwapHost` 换新 host）。OCI root/bind 在 Sentry 内部直接转为 decorfs `MountOptions` 与 `PreparedMount`，不经跨语言挂载 FD 批次，见 [decorfs](../storage/overview.md)。

| 方法分组 | 典型方法与调用模式 | 参数与返回契约 |
|---|---|---|
| 状态快照 | `State`（同步） | 同一锁内生成只读 `*StateSnapshot`（`Status()` 对应 `ContainerStatus` 枚举值、`ExitCode()`），Kotlin 构造 `SentryState` 不重读实时状态 |
| 子容器生命周期 | `CreateSubcontainerAsync` / `StartSubcontainerAsync` / `WaitSubcontainerAsync` / `DestroySubcontainerAsync`（`suspend`） | 传 `containerID`、`specJSON`、`Rootfs` bytes、可选 `pidTargetID`/`ipcTargetID` 与 stdio FD；`Wait*` 返回退出码 |
| 进程与 exec | `ExecAsync`、`ProcessesAsync`、`StatsAsync`、`MemoryUsageAsync`（`suspend`） | 使用 `contracts/proto/asl/hosted/bindings.proto` 编码字节（`ExecRequest`、`ProcessList`、`ContainerStats`、`MemoryUsage`）；`Processes` 复用 gVisor `control.Processes` 不暂停 guest；`ExecSession.WaitExitAsync` 挂起等待退出码 |
| cgroup 与文件 | `ReadCgroupControl` / `WriteCgroupControl` / `UpdatePidsLimit`；`StatPathAsync` / `ArchivePathAsync` / `ExtractToDirAsync`（`suspend`） | cgroup 传字符串与 `int64`（见[cgroup 控制](../kernel/capabilities.md#cgroup-控制)）；文件操作传容器路径、管道 FD（Kotlin `detachFd` 移交 Go）与 `ExtractOptions` bytes，返回 `PathStat` / `FileOpResult` bytes |
| 流式导出与跟踪 | `ReadFile` / `DumpStacks` / `Profile` / `MetricMetadata` / `ExportMetrics` / `TraceMetadata` / `StreamTrace`（同步建链）；`CreateTrace` / `ListTrace` / `DeleteTrace`（同步） | 流式方法返回 `StreamDescriptors` 两个 FD，由 Kotlin `adoptFd` 构造 [`SharedReadableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel)；trace 使用 `trace.proto` 的 `TraceCreateRequest` / `TraceSessionList` |
| 网络与转发 | `ConnectAsync`（`suspend`）；`Redirect` / `AddNetworkInterface` / `RemoveNetworkInterface` / `AddRoute` / `RemoveRoute`（同步） | `ConnectAsync` 连上后才交付 Unix socket FD（中途取消立即关闭）；网卡与路由传 `NetworkInterface`/`Route` bytes 与 `link` FD（出错时 Go 关闭 `link`），语义见[连接与转发](../kernel/network.md#连接与转发)与[加入的网卡](../kernel/network.md#加入的网卡) |
| 能力与诊断 | `ExecutorUsage`、`CPUFeatures`、`SyscallCompatibility`、`SetLogLevel`（同步） | 返回 `ExecutorUsageSnapshot`、`CpuFeatures`、`SyscallCompatibility` 编码字节（`ExecutorPhase` 仅接受 `ACTIVE`/`CLEANING`/`IDLE`/`RETIRING`） |

#### `EngineStartAsync`

`bind.EngineStartAsync`（Kotlin `suspend fun engineStart(...)`）在 engine Employee 进程启动 dockerd，见[容器引擎](../engine/overview.md)：传入 `root`（`<dataDir>/engine`）、`dataDir`、`apiSocket`（抽象 socket 名）、逗号分隔的 `platformList`（如 `linux/arm64,linux/amd64`）与 `SuspendHost`（`EngineContainerHost` 实现，把 containerd task 映射到子 Sentry 的 `SentryControl`），返回 `*engine.Daemon`（提供 `StopAsync`、`ContainerExited`、`SocketPath`、`ReadConfigAsync`/`UpdateConfigAsync` 与 `ProbeRegistryAsync`）。

`engine.Host` 中除 `Signal` / `SignalForeground` 保持同步外，其余跨进程 Binder RPC（`CreateAsync`、`StartAsync`、`RestoreAsync`、`PauseAsync`、`ResumeAsync`、`CheckpointAsync`、`DeleteAsync`、`WriteCgroupControlAsync`、`Add/RemoveNetworkInterfaceAsync`、`Add/RemoveRouteAsync`、`ConnectAsync`、`RedirectAsync`、`ExecAsync`、`ProcessesAsync`、`StatsAsync`、`StatPathAsync`、`ArchivePathAsync`、`ExtractToDirAsync`）均走 `goasync.Await*` 接入 containerd task `ctx`。Kotlin 侧在挂起前同步 `adoptFd` 接管所有传入 FD；Go ↔ Go 共享的 PB 载荷（`Rootfs`、`ExecRequest`、`NetworkInterface`、`Route`、`ProcessList`、`ContainerStats`、`PathStat`、`ExtractOptions`、`FileOpResult`）经 `SentryControl` 以 `ByteArray` 零解包透传。

### 日志与 JSON 保留边界

Android 侧 Go 日志统一经 `runtime/core/sentry/pkg/logcat` 调用 `liblog` 的 `__android_log_write`（Sentry 标签 `Sentry`，dockerd 标签 `dockerd`），不经 Kotlin 回调；Go panic 仍走 gomobile 的 stderr 错误通道。

JSON 仅保留在四处边界：`config.json` / `SentryArguments.specJson`（OCI 原文，其中 `rootfs` 为 Base64 编码的 Protobuf `Rootfs`）、`TradeFactory` `KSerializer` / `EmployeeStore.arguments_json`、以及 `runsc state`/`list` 的 stdout 文本。rootfs 是调用方事先准备的[执行输入](../kernel/assets-and-rootfs.md)，绑定层不安装程序也不读取 App 示例资源。

---

## Kotlin ↔ Rust（`UniFFI 0.33` 与 `AIDL NDK Binder`）

基础底座、执行端、音频与显示四个原生 Rust 库统一由 Bazel 驱动 `uniffi-bindgen`（`0.33.0`）在输出树生成 Kotlin 绑定；JNA 仅用于直接调用 Android NDK 系统库并统一收口于 `//framework/compat/jna`（按 `.so` 命名：`LibBinderNdk` 经 `Library.OPTION_ALLOW_OBJECTS` + `JNIEnv.CURRENT` 调用 `libbinder_ndk.so` 的 `AIBinder_toJavaBinder`/`AIBinder_fromJavaBinder`/`AIBinder_decStrong`；`LibAndroid` 调用 `libandroid.so` 的 `ANativeWindow_*`），Go 与 Rust 两侧均不导出自定义 JNI 符号。

| 原生库与所属工种 | 导出模式 | 主要对象与方法 | 所有权与线程模型 |
|---|---|---|---|
| `framework/foundation/native`（`libasl.foundation.so`，零 Tokio） | 同步 UniFFI + `&[u8]`/`&mut [u8]` 零拷贝 | `NativeSharedReader` / `NativeSharedWriter` / `openSharedByteStreamPair`；`NativeUnixSocket` / `NativeUnixServerSocket` | 供 `framework/foundation` 的 `SharedReadableChannel`/`SharedWritableChannel` 与 `UnixSocket`/`UnixServerSocket` 懒加载调用；`MmapGuard`、`OwnedFd` 与进程本地 `eventfd` 协同 `poll` 阻塞等待，无锁唤醒并确定性 `munmap`/关 FD |
| `runtime/core/shim`（`ExecutorTrade`） | UniFFI + AIDL NDK Binder（`libbinder_ndk.so` + `cxx.rs`） | UniFFI `createExecutorBinder(maxThreads, trustedUid, cacheDir)` → `+1` `AIBinder*`（`ULong`）；`IExecutor` `BnExecutor` 承载 `attach` / `createThread` / `startThread` / `filesUpdated` / `setProcessName` | `ExecutorTrade` 调 UniFFI `createExecutorBinder`，经 `LibBinderNdk.toJavaBinder`（含 `AIBinder_decStrong`）转为 `IBinder`；Sentry 经 `LibBinderNdk.fromJavaBinder` 转 `+1` `AIBinder*` 交 Go `BpExecutor` 独占接管并挂接 `AIBinder_linkToDeath`。Rust 入参 FD 经 `dup_borrowed`（`F_DUPFD_CLOEXEC`）接管独立 `OwnedFd`，`attach` 返回的 `/proc/self/{fd,limits}` 经 `ExecutorAttachResult` 序列化后立即释放本地副本 |
| `runtime/audio/native`（`AudioTrade`） | Tokio 异步 UniFFI（`async_runtime = "tokio"`） | `AudioServer`：`open(path)`、`nextActivity()`、`setFocus(FocusMode)`、`shutdown()` | `open`/`setFocus`/`shutdown` 经 `spawn_blocking` 与 `tokio::sync::Mutex` 串行进入 PulseAudio 主循环，不阻塞 Kotlin 协程；`nextActivity()` 驱动 Android AudioFocus 状态机，见[音频子系统](../media/audio.md) |
| `runtime/display/native`（`DisplayTrade`） | Tokio 异步 UniFFI + 非阻塞推送 | `NativeDisplaySession`：`open`、`gpuInfo`、`attachWindow`、`detachWindow`、`updateScale`、`updateDisplayMetrics`、`setViewport`、`nextDisplayEvent`、`nextVideoCommand`、`sendInputEvents`、`setClipboard`、`sendImeCommit`、`video_*` 回调、`shutdown` | 窗口附着/分离异步投递到 `asl-vsync` 线程并等 `oneshot` 回执；Wayland 事件与视频解码命令经 `mpsc` 以 `suspend` 拉取回传 Kotlin；输入与视口变更走非阻塞入队，见[显示与图形架构](../media/architecture.md) |

Rust 原生库加载时均初始化 Android logcat 后端，不经回调回传日志。UniFFI 错误通过 `#[derive(uniffi::Error)]` 映射为强类型 Kotlin 异常，NDK Binder 通过 `ndk::ScopedAStatus`（`EX_SECURITY`/`EX_ILLEGAL_ARGUMENT`/`EX_ILLEGAL_STATE`）回传明确状态。

---

## Protobuf 契约与多语言生成

所有跨语言协议源统一放在 `contracts/proto/`；Go、JVM、Python（`devtools/cli`）与 Rust（`runtime/core/shim`）全部由 Bazel 从同一来源在输出树中生成，源码树零落盘，仓库亦无 `.pb.cc` 生成物。

```mermaid
flowchart TB
    Proto["contracts/proto/rosetta<br/>唯一 Protobuf 契约源（输出树同源生成）"]
    Proto --> BazelGo["Go：buf + protoc-gen-go"]
    Proto --> BazelJvm["JVM：protoc + grpc-java/kotlin"]
    Proto --> BazelPy["Python：protoc + pyi + grpclib"]
    Proto --> Prost["Rust：prost-build + 唯一 protoc"]
    BazelGo --> Core["runtime/core/sentry<br/>sentry · engine"]
    BazelJvm --> AndroidConsumers["runtime/core/android<br/>devtools/android"]
    BazelPy --> DevTools["devtools/cli<br/>Cosmo Python Fat APE"]
    Prost --> Rust["runtime/core/shim<br/>Executor 引导协议"]
```

- **Go（`runtime/core/sentry`）**：Bazel 通过 `//bazel/rules:go_proto.bzl` 直接调用固定版本 `protoc`、`protoc-gen-go` 与 `protoc-gen-go-grpc` 生成 Go 代码喂给 `rules_go`。
- **JVM / Kotlin（`//contracts/proto:proto_jvm`）**：`//bazel/rules:jvm_proto.bzl` 复用仓库唯一 `protoc`、gRPC Java 与 gRPC Kotlin 插件生成 `JavaInfo` 绑定，供 `//runtime/core/android` 与 `//devtools/android` 消费。
- **Python（`devtools/cli`）**：Bazel 从只读 `3rdparty/gvisor` 提取 `SandboxOptions` 原始描述符（`sandbox_options.binpb`），单次调用唯一 `@protobuf//:protoc` 与 `grpclib.plugin.main`，同时传入 `//contracts/proto:all_protos` 与 `--descriptor_set_in`，一次性产出全部 `*_pb2.py`、`*_pb2.pyi` 与 `*_grpc.py`（`DevToolsEdgeBase`/`DevToolsEdgeStub`），供 Fat APE 与 `mypy --strict` 消费。
- **Rust（`runtime/core/shim`）**：`build.rs` 调用 `prost-build` 并通过环境变量 `PROTOC` 使用 Bazel 提供的唯一预编译 `protoc`（禁止 `protoc-bin-vendored`），运行时只依赖 `prost`，不将 `protoc` 放进 APK。

工具版本分别由 [MODULE.bazel](../../../MODULE.bazel)、[bazel/toolchains/android_versions.bzl](../../../bazel/toolchains/android_versions.bzl)、[Cargo.lock](../../../Cargo.lock) 与 [devtools/cli/uv.lock](../../../devtools/cli/uv.lock) 固定。

| schema（位于 `contracts/proto/asl/`） | 消费端与职责 |
|---|---|
| `devtools/edge.proto` | Python（`devtools/cli`）/ JVM（`devtools/android`）；`DevToolsEdge` 双向流与 `runsc`/`display` 命令帧，见[启动握手与流协议](../devtools/protocol.md) |
| `hosted/bindings.proto` | Go / JVM / Python；`ExecRequest`、`ProcessList`、`MemoryUsage`（[容器内存用量](../kernel/capabilities.md#内存文件与用量)）、`ContainerStats`、`NetworkInterface`、`Route`、`ExecutorUsageSnapshot` 等共享结构 |
| `hosted/stream.proto` | Go / Rust（`framework/foundation/native`）；[`SharedReadableChannel`/`SharedWritableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) 的 `SOCK_SEQPACKET` 控制帧 |
| `hosted/trace.proto` | Go / JVM / Python；gVisor seccheck 事件会话配置 |
| `hosted/executor.proto` | Go / JVM / Rust（`runtime/core/shim`）；[Executor 引导、就绪与映射批次协议](executor-channel.md#引导消息与就绪握手) |
| `sandboxexec/proto/sandbox_options.proto`（`3rdparty/gvisor` 只读描述符） | Python（`devtools/cli`）；`devtools runsc sandboxexec --options` 的 textproto / 二进制解析 |
