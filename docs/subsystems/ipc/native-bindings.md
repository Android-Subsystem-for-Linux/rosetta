# 原生绑定边界与 Protobuf 契约

[文档目录](../../README.md) · [Binder 协议](binder.md) · [Executor 通道](executor-channel.md) · [术语表](../../guide/glossary.md)

**ASL 在 Android 进程内按职责使用三套跨语言原生边界：`framework/gobind` + `goasync`（Kotlin ↔ Go）、`UniFFI 0.33`（Kotlin ↔ Rust，按库选择同步或 Tokio 异步）与 `AIDL NDK Binder`（Sentry Go ↔ Executor Rust 直连），跨语言复合消息由 `contracts/proto/` 单源生成，二进制线协议由 `contracts/abi/` 单源维护。**

共同边界原则：
- 普通标量与固定小对象直接传强类型；
- 跨 Go / Kotlin / Rust / Python 共享的集合与结构使用 `contracts/proto/` 同源 Protobuf 编码字节，不手写镜像 DTO；
- 阻塞、I/O 与可取消长等待一律异步化为 Kotlin `suspend` 协程，不在调用或 Binder 线程内阻塞；
- OCI `config.json`、`daemon.json` 与 Room 参数快照继续保留 JSON。

| 边界方案 | 服务工种 / 场景 | 异步与取消模型 | FD 与载荷策略 |
|---|---|---|---|
| `framework/gobind + goasync` | `EngineTrade`（`libasl.core.engine.so`）、`SentryTrade`（`libasl.core.sentry.so`）及任意外挂 Go 工种（Kotlin ↔ Go） | 全 APK 唯一 `//framework/gobind` 运行时（包门面 `<clinit>` 自动 `Seq.load`）；`*Async(..., cb) goasync.CancelHandle` 生成双向 `suspend`，取消穿透 Go `context.Context` | 标量/OCI JSON 直传；集合走 `contracts/proto/` `[]byte`（入口同步 `bytes.Clone`）；FD 经 `int64` + `adoptFd`/`detachFd` 显式移交 |
| `UniFFI 0.33`（同步 / Tokio 异步） | `android`、`ExecutorTrade`、`display/client`、`TpmTrade`（同步，零 Tokio）；`AudioTrade`、`BluetoothTrade`、`CameraTrade`、`CodecTrade`、`DisplayTrade`（Tokio 异步） | 同步零拷贝直调或 `#[uniffi::export(async_runtime = "tokio")]` 暴露 `suspend` 与 `mpsc` 事件流 | 强类型 record/enum 与 `&[u8]`/`&mut [u8]` 零拷贝；`ExecutorTrade` 经 `createExecutorBinder` 取 `+1` `AIBinder*`，再经 `//framework/compat/jna` 的 `LibBinderNdk` 转为 `IBinder` |
| `AIDL NDK Binder` | Sentry Go → Executor Rust（`IExecutor`） | 同步 NDK 事务承载 `attach` / `createThread` / `filesUpdated`，`oneway` 承载 `setProcessName` / `setProcessPriority`，不经 Kotlin/JVM | 单源 `IExecutor.aidl` / `ExecutorAttachResult.aidl` 生成 C++ `Bp`/`Bn` 绑定；`ExecutorBootstrap` / `ExecutorReady` / `FilesUpdate` 走 PB bytes，入参 FD 经 `BorrowedScopedFd`/`BorrowedScopedFdVector` + `dup_borrowed` 交接，`attach` 返回的 `/proc/self/{fd,limits}` FD 由 `ScopedFileDescriptor` 移交后自动关闭本地副本 |

```mermaid
flowchart TB
    Call["Kotlin / Go / Rust 跨语言边界"] --> Go["Kotlin ↔ Go<br/>framework/gobind + goasync<br/>libasl.core.{engine,sentry}.so"]
    Call --> RustSync["Kotlin ↔ Rust（同步 UniFFI 0.33）<br/>android · core.shim · display.client · tpm"]
    Call --> RustAsync["Kotlin ↔ Rust（Tokio 异步 UniFFI 0.33）<br/>audio · bluetooth · camera · codec · display"]
    Call --> NdkB["Go ↔ Rust 直连（AIDL NDK Binder）<br/>BpExecutor ↔ BnExecutor（IExecutor）"]
    Proto["contracts/proto/asl/"] --> Go & RustSync & RustAsync
    Abi["contracts/abi/{shim,hosted,netring,executor,kms,input}/"] --> Go & RustSync & RustAsync & NdkB
```

---

## Kotlin ↔ Go（`gomobile` + `goasync`）

锁定的 gomobile 支持标量、`[]byte`、已绑定包中的命名对象指针和接口，不支持 `[]string`、结构切片、整数切片或 map。对象字段逐个 getter 会跨 JNI，集合不采用 `Len/Get` 逐项取值，PB 生成类型也不直接暴露给 gobind。

### 共享运行时与多 Go 工种拆分（`framework/gobind`）

受 Go `c-shared` 单进程单运行时的底层限制，结合 Employee 单进程终生承载单一工种的架构，全仓通过 `//framework/gobind`、`tools/gobind-bazel` 与 `//bazel/rules:gobind.bzl` 支持任意数量的独立 Go 工种 `.so`：

- **全 APK 唯一共享运行时（`//framework/gobind`）**：由 `gobind_runtime_java` 调用 `tools/gobind-bazel -runtime-only` 输出确定性 `.srcjar`，承载全 APK 唯一的 `go.Seq`、`go.Universe`、`go.error`、`go.GoException` 与 `GoAsync.kt`。`go.Seq` 不依赖 `android.content.Context` 也不硬编码库名，提供并发安全的 `Seq.load(libraryName)`（使用 `loadingThread` 保护半初始化窗口，直到 `Universe.touch()` 成功后才发布 `loadedLibrary`；同一进程重复加载不同 Go `.so` 直接抛 `IllegalStateException`）。
- **独立 Go 工种编译与自动加载**：各 Go 工种通过 `gobind_native_library`（强制传入 `-libname`，经 `go_binary` + `android_elf_audit` 产出带对应 `DT_SONAME` 的 16 KB 对齐 `.so`）与 `gobind_android_library`（`deps` 与 `exports` 指向 `//framework/gobind`）独立生成绑定；生成的包门面 `<clinit>` 自动调用 `Seq.load("<lib_name>")`，业务 Kotlin 侧不手写加载逻辑：
  - `//runtime/core/engine` → `libasl.core.engine.so`（`:engine_gobind`，包 `com.github.asl.sys.core.engine.gobind`；零 gVisor 内核、`libbinder_ndk` 与 `libc++_shared.so` 依赖）；
  - `//runtime/core/sentry` → `libasl.core.sentry.so`（`:sentry_gobind`，包 `com.github.asl.sys.core.sentry.gobind`；零 Moby/BuildKit/Containerd 依赖）。

### 双向异步与协程契约

阻塞、I/O、跨进程 Binder 与长等待方法统一按 `*Async(..., cb *Completion) goasync.CancelHandle` 约定生成 `suspend` 绑定，不占住 JNI 或 Go 线程：

| 方向 | Go 侧原语（`framework/gobind/goasync`） | `gobind-bazel` 生成的 Kotlin 产物 | 取消与异常语义 |
|---|---|---|---|
| Kotlin → Go | `Run` / `RunVoid` / `RunInt64` / `RunString` / `RunBytes` 派生 `context.Context` 并在 goroutine 内执行（带 panic 恢复） | `<Pkg>Async.kt` 去掉 `Async` 后缀与 `cb` 生成 `suspend fun`（如 `sentry.boot`、`engine.start`、`Sentry_.waitDone`、`Daemon.probeRegistry`、`ExecSession.waitExit`） | 协程取消触发 `CancelHandle.cancel()` 取消 Go `ctx`；`canceled=true` 映射 `CancellationException`，业务错误映射 `GoException`（由 `BinderRpc` 转为 Binder 可序列化的 `IllegalStateException`） |
| Go → Kotlin | `Await` / `AwaitVoid` / `AwaitInt64` / `AwaitString` / `AwaitBytes` 等待回调；`ctx` 取消时调用 `CancelHandle.Cancel()` 并等待宿主回调结束 | `Suspend<Iface>.kt` 生成 `interface Suspend<Iface>` 与 `toGobind(scope)` 适配器（如 `SuspendSentryHostProxy`、`SuspendSpawnedExecutor`、`SuspendHost`） | `launchGobindProxy` 以 `CoroutineStart.UNDISPATCHED` 启动，保证 `ParcelFileDescriptor.adoptFd` 与 `try/finally` 在即时取消时仍确定性关闭 FD；`Await` 等 Kotlin `finally` 完成后再返回以防借用 FD 提前关闭 |

安全不变量（由 `goasync_test` 回归守护）：

- **`[]byte` 临时借用防 UAF**：gomobile 对所有 Java → Go 的 `[]byte` 入参采用 `modeTransient`（`GetByteArrayElements` 零拷贝），Go 方法返回时 C 侧立即 `ReleaseByteArrayElements`。所有 Kotlin → Go 的 `*Async(..., data []byte, ...)` 必须在起 goroutine 前同步 `bytes.Clone(data)`，`BytesCompletion.Resolve` 同样在发往 channel 前先 `bytes.Clone`。
- **跨 JNI 接口值必须可哈希**：gomobile 的 `seq.ToRefNum` 以 `map[any]int32` 索引所有跨边界 Go 对象，含函数字段的 `CancelHandle` 与 `*Completion` 实现一律使用指针接收者。
- **热路径与瞬时操作保持同步**：`State`、`SwapHost`、`ExecutorUsage`、`SetLogLevel`、`Signal`、`SignalForeground`、`SocketPath`、`ContainerExited` 以及仅做非阻塞建链的 `SharedReadableChannel` 启动方法保持同步；`CreateThread` 等 `IExecutor` 控制调用由 Sentry Go 经 NDK `libbinder_ndk.so` 直连 Executor Rust，不经 Kotlin。`OpenAssetFDAsync` 经 `goasync.AwaitInt64` 接入 `:boss` 上 `AssetFileProvider` 的 `ContentProvider.openFile`，在 IO 协程内完成跨进程获取而不占住 Sentry Go 线程。

### 入口与工种方法契约

#### `sentry.BootAsync` 与 `Sentry`

`sentry.BootAsync`（位于 `runtime/core/sentry/pkg/trades/sentry`，Kotlin `suspend fun boot(...)`）一次传入 `containerID`、`dataDir`（decorfs 在其下定位 `decorfs/`）、原始 OCI `specJSON`、编码后的 `Rootfs` bytes（Go 入口同步 `bytes.Clone`）与 `SuspendSentryHostProxy`（包装本 Employee 的 `EmployeeHost`：`SpawnExecutorAsync` 返回的 `SpawnedExecutor` 提供 `TakeBinder` 一次性移交 NDK `AIBinder*`、`DetachAsync` 等待死亡、`AbortAsync` 先调 `stop` 再等死亡；Boss 重启认养后经 `SwapHost` 换新 host）。OCI root/bind 在 Sentry 内部直接转为 decorfs `MountOptions` 与 `PreparedMount`，不经跨语言挂载 FD 批次，见 [decorfs](../storage/overview.md)。

| 方法分组 | 典型方法与调用模式 | 参数与返回契约 |
|---|---|---|
| 状态快照 | `State`（同步） | 同一锁内生成只读 `*StateSnapshot`（`Status()` 对应 `ContainerStatus` 枚举值、`ExitCode()`），Kotlin 构造 `SentryState` 不重读实时状态 |
| 容器与子容器生命周期 | `StartAsync` / `RestoreAsync` / `CheckpointAsync` / `PauseAsync` / `ResumeAsync` / `StopAsync` / `WaitDoneAsync` / `TrimIdleExecutorsAsync`；`Create/Start/Wait/DestroySubcontainerAsync`（`suspend`） | 根容器启停与快照恢复、空闲池回收；子容器传 `containerID`、`specJSON`、`Rootfs` bytes、可选 `pidTargetID`/`ipcTargetID` 与 stdio FD；`Wait*` 返回退出码 |
| 进程与 exec | `ExecAsync`、`ProcessesAsync`、`StatsAsync`、`MemoryUsageAsync`（`suspend`） | 使用 `contracts/proto/asl/hosted/bindings.proto` 编码字节（`ExecRequest`、`ProcessList`、`ContainerStats`、`MemoryUsage`）；`Processes` 复用 gVisor `control.Processes` 不暂停 guest；`ExecSession.WaitExitAsync` 挂起等待退出码 |
| cgroup 与文件 | `ReadCgroupControl` / `WriteCgroupControl` / `UpdatePidsLimit`（Go 侧同步，`SentryControl` 为 `suspend`）；`StatPathAsync` / `ArchivePathAsync` / `ExtractToDirAsync`（`suspend`） | cgroup 传字符串与 `int64`（见[cgroup 控制](../kernel/capabilities.md#cgroup-控制)）；文件操作传容器路径、管道 FD（Kotlin `detachFd` 移交 Go）与 `ExtractOptions` bytes，返回 `PathStat` / `FileOpResult` bytes |
| 流式导出与跟踪 | `ReadFile` / `DumpStacks` / `Profile` / `MetricMetadata` / `ExportMetrics` / `TraceMetadata` / `StreamTrace`（同步建链）；`CreateTrace` / `ListTrace` / `DeleteTrace`（同步） | 流式方法返回 `StreamDescriptors` 两个 FD，由 Kotlin `adoptFd` 构造 [`SharedReadableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel)；trace 使用 `trace.proto` 的 `TraceCreateRequest` / `TraceSessionList` |
| 网络与转发 | `ConnectAsync`（`suspend`）；`Redirect` / `AddNetworkInterface` / `RemoveNetworkInterface` / `AddRoute` / `RemoveRoute`（同步） | `ConnectAsync` 连上后才交付 Unix socket FD（中途取消立即关闭）；网卡传 `NetworkInterface` bytes 与三枚 `netring` FD（`ringMemFD`/`txEventFD`/`rxEventFD`，出错时 Go 关闭全部三枚 FD），路由传 `Route` bytes，语义见[连接与转发](../kernel/network.md#连接与转发)与[加入的网卡](../kernel/network.md#加入的网卡) |
| 能力与诊断 | `ExecutorUsage`、`CPUFeatures`、`SyscallCompatibility`、`SetLogLevel`（同步） | 返回 `ExecutorUsageSnapshot`、`CpuFeatures`、`SyscallCompatibility` 编码字节（`ExecutorPhase` 仅接受 `ACTIVE`/`CLEANING`/`IDLE`/`RETIRING`） |

#### `engine.StartAsync`

`engine.StartAsync`（位于 `runtime/core/engine`，Kotlin `suspend fun start(...)`）在 engine Employee 进程启动 dockerd，见[容器引擎](../engine/overview.md)：传入 `root`（`<dataDir>/engine`）、`dataDir`、`apiSocket`（抽象 socket 名）、逗号分隔的 `platformList`（如 `linux/arm64,linux/amd64`）与 `SuspendHost`（`EngineContainerHost` 实现，把 containerd task 映射到子 Sentry 的 `SentryControl`），返回 `*engine.Daemon`（提供 `StopAsync`、`ContainerExited`、`SocketPath`、`ReadConfigAsync`/`UpdateConfigAsync` 与 `ProbeRegistryAsync`）。

`engine.Host` 中除 `Signal` / `SignalForeground` 保持同步外，其余跨进程 Binder RPC（`CreateAsync`、`StartAsync`、`RestoreAsync`、`PauseAsync`、`ResumeAsync`、`CheckpointAsync`、`DeleteAsync`、`WriteCgroupControlAsync`、`Add/RemoveNetworkInterfaceAsync`、`Add/RemoveRouteAsync`、`ConnectAsync`、`RedirectAsync`、`ExecAsync`、`ProcessesAsync`、`StatsAsync`、`StatPathAsync`、`ArchivePathAsync`、`ExtractToDirAsync`）均走 `goasync.Await*` 接入 containerd task `ctx`。Kotlin 侧在挂起前同步 `adoptFd` 接管所有传入 FD；Go ↔ Go 共享的 PB 载荷（`Rootfs`、`ExecRequest`、`NetworkInterface`、`Route`、`ProcessList`、`ContainerStats`、`PathStat`、`ExtractOptions`、`FileOpResult`）经 `SentryControl` 以 `ByteArray` 零解包透传。

### 日志与 JSON 保留边界

Android 侧 Go 日志统一经 `framework/logcat` 调用 `liblog` 的 `__android_log_write`（Sentry 标签 `Sentry`，dockerd 标签 `dockerd`），不经 Kotlin 回调；Go panic 仍走 gobind 的 stderr 错误通道。

JSON 仅保留在五处文本/配置边界：OCI `config.json` / `SentryArguments.specJson`、`TradeFactory` `KSerializer` / `EmployeeStore.arguments_json`（其中 `SentryArguments.rootfs` 以 Base64 编码的 Protobuf `Rootfs` 保存）、Docker `daemon.json` 及 `EngineControl` 镜像源探测结果、以及 `runsc state`/`list` 的 stdout 文本。rootfs 是调用方事先准备的[执行输入](../kernel/assets-and-rootfs.md)，绑定层不安装程序也不读取 App 示例资源。

---

## Kotlin ↔ Rust（`UniFFI 0.33` 与 `AIDL NDK Binder`）

全部 **9 个**宿主原生 Rust 库统一由 Bazel 驱动 `uniffi-bindgen`（`0.33.0`）在输出树生成私有 Kotlin 绑定（`uniffi_android_library` 默认可见性为 `//visibility:private`，由同域 Kotlin 模块封装或受控转出）；JNA 仅用于直接调用 Android NDK 系统库并统一收口于 `//framework/compat/jna`（按 `.so` 命名：`LibBinderNdk` 调用 `libbinder_ndk.so` 的 `AIBinder_toJavaBinder`/`AIBinder_fromJavaBinder`/`AIBinder_decStrong`；`LibAndroid` 调用 `libandroid.so` 的 `ANativeWindow_*`），Go 与 Rust 两侧均不导出自定义 JNI 符号。

### 同步零 Tokio 导出（4 个库）

| 原生库与所属域 | 主要对象与方法 | 所有权与线程模型 |
|---|---|---|
| `framework/android/native`（`libasl.android.so`） | `NativeSharedReader` / `NativeSharedWriter` / `openSharedByteStreamPair`；`NativeUnixSocket` / `NativeUnixServerSocket` | 供 `framework/android` 懒加载；`&[u8]`/`&mut [u8]` 零拷贝、`MmapGuard`、`OwnedFd` 与进程本地 `eventfd` 协同 `poll` 阻塞等待 |
| `runtime/core/shim`（`libasl.core.shim.so`，`ExecutorTrade`） | UniFFI `createExecutorBinder(maxThreads, trustedUid, cacheDir)` → `+1` `AIBinder*`；`IExecutor` `BnExecutor` 承载 `attach` / `createThread` / `filesUpdated` / `oneway setProcessName` / `oneway setProcessPriority` | `ExecutorTrade` 经 `LibBinderNdk.toJavaBinder` 转为 `IBinder`；Sentry 经 `fromJavaBinder` 交 Go `BpExecutor` 独占接管并挂 `AIBinder_linkToDeath`。入参 FD 经 `dup_borrowed` 接管独立 `OwnedFd` |
| `runtime/display/client/native`（`libasl.display.client.so`，前台显示客户端） | 同步 UniFFI + `DisplayActivity` `android_main`：直接生成 `com.github.asl.sys.display.client.DisplayInputClient`（含 `shutdown()`）与结构化值类型（`ImeViewport` / `CursorSpan` / `SafeInsets` / `TouchMode` / `TouchVisual` / `GestureFeedback` / `DisplayInputEvent`），由 `runtime/display/client/android` 以 `DisplayActivity` 与 `DisplayClient` 闭环宿主表面、连接、剪贴板与事件流 | 独立 `ALooper` 线程处理原生触控/按键/`GameTextInput`，经 `SOCK_SEQPACKET` 直发至 `DisplayTrade` 的 `InputHub` |
| `runtime/tpm/native`（`libasl.tpm.so`，`TpmTrade`） | `NativeTpmSession`：`open`、`shutdown`；同步回调接口 `TpmStateStore`（`load`/`store`/`delete`/`sealCheckpoint`/`unsealCheckpoint`） | 单容器独占进程（因 `libtpms` 进程全局 C 状态），单线程 Tokio 承载 `dev.asl.Tpm1` P2P D-Bus 服务，经同步 UniFFI 回调 Kotlin `EncryptedTpmStateStore` 完成 AndroidKeyStore 加解密，见[虚拟 TPM 2.0](../devices/tpm.md) |

### Tokio 异步导出（5 个库，`async_runtime = "tokio"`）

| 原生库与所属工种 | 主要对象与方法 | 所有权与线程模型 |
|---|---|---|
| `runtime/audio/native`（`libasl.audio.so`，`AudioTrade`） | `AudioServer`：`open`、`isIdle`、`nextActivity`、`setFocus`、`setCaptureAuthorized`、`shutdown`；回调 `AudioCallbacks`（`hasRecordAudioPermission`、`onCaptureDemand`） | `open`/`shutdown` 经 `spawn_blocking` 与互斥锁进入 PulseAudio 主循环；`isIdle`、`setFocus` 与 `setCaptureAuthorized` 无锁原子读写并唤醒播放/采集 `WakeEvent`，见[音频子系统](../media/audio.md) |
| `runtime/bluetooth/native`（`libasl.bluetooth.so`，`BluetoothTrade`） | `NativeBluetoothSession`（`open`/`push*`/`activeSessionCount`/`shutdown`）、`NativeStreamHandle`（`recv`/`send`/`closeStream`）与异步回调接口 `BluetoothHost` | `bt.sock` P2P D-Bus（`dev.asl.Bluetooth1`，`zbus 6.7.0` + `SCM_RIGHTS` `SOCK_SEQPACKET`）与 MGMT/SDP/BLE AD/流中继运行在 Tokio；全部 BlueZ 5.88 LGPL 对象（`libbluez_shared.so`）严格运行在唯一 `asl-bt-reactor` 线程，原生 Unix FD 不越界至 Kotlin，见[虚拟蓝牙](../devices/bluetooth.md) |
| `runtime/display/native`（`libasl.display.so`，`DisplayTrade`） | `NativeDisplaySession`：`open`、`gpuInfo`、`openInputChannel`、`attachWindow`、`detachWindow`、`updateScale`、`updateDisplayMetrics`、`updateSafeInsets`、`setViewport`、`setImeOcclusion`、`setClipboard`、`nextDisplayEvent`、`shutdown` | 窗口附着/分离异步投递到 `asl-vsync` 线程并等 `oneshot` 回执；`KmsServer` 与 `AgentBridge` 事件经 `mpsc` 以 `suspend` 回传 Kotlin，见[显示架构](../display/architecture.md) |
| `runtime/codec/native`（`libasl.codec.so`，`CodecTrade`） | `NativeCodecSession`：`open`、`isIdle`、`nextCodecEvent`、`nextVideoCommand`、`videoFillInputBuffer`、`videoCompleteCommand`、`videoOn{Input,Output,FormatChanged,Error}`、`videoHostClosed`、`shutdown` | 异步解码命令与回调复用 `CodecTrade` 独占进程 `QueuedWork`，`videoFillInputBuffer` 经 `&mut [u8]` 零拷贝直填 `MediaCodec` `DirectByteBuffer`；编码由每实例独立 Rust NDK `AMediaCodec` GL 线程执行，见[硬件视频编解码](../media/video.md) |
| `runtime/camera/native`（`libasl.camera.so`，`CameraTrade`） | `NativeCameraSession`：`open`、`onCpuFrame`、`updateStreamTransform`、`reportStreamError`、`activeStreamCount`、`shutdown`；异步回调接口 `CameraHost`（`onActiveStreamsChanged`、`startStream`、`stopStream`） | P2P D-Bus（`dev.asl.Camera1`）与多路扇出运行在 Tokio，经 UniFFI 0.33 异步 foreign trait `CameraHost` 直调 Kotlin 启停流；CPU 通路零拷贝传入回卷 `DirectByteBuffer` 经 `asl_libyuv` 写入预映射 `memfd`；HW 通路仅在活跃流期间维护 `MediaImageReader` + `asl-cam-gl-*` 线程，见[摄像头子系统](../media/camera.md) |

除轻量的 `libasl.android.so`（不引入 `android_logger`，全部错误经强类型 UniFFI 异常上抛）外，其余业务 Rust 原生库在加载时均初始化 Android logcat 后端，不经回调回传日志。UniFFI 错误通过 `#[derive(uniffi::Error)]` 映射为强类型 Kotlin 异常，NDK Binder 通过 `ndk::ScopedAStatus`（`EX_SECURITY`/`EX_ILLEGAL_ARGUMENT`/`EX_ILLEGAL_STATE`）回传明确状态。

---

## P2P D-Bus 控制面契约（`contracts/dbus/`）

非实时跨进程控制面统一使用无 `dbus-daemon` 的点对点 D-Bus（`AF_UNIX SOCK_STREAM` + SASL `EXTERNAL` 同 UID 鉴权或 `ANONYMOUS` 跨 UID 绑定挂载鉴权 + 原生 `SCM_RIGHTS` FD 传递），以 `contracts/dbus/`（Rust `zbus 6.7.0` `#[zbus::interface]`）为唯一契约定义源：

- **Rust 服务端与客户端**：共用 `//framework/dbus`（`P2pDbusServer`、`AuthMode::{External,Anonymous}`、`syscalls::Errno` ↔ `dev.asl.Error.<NAME>` 双向映射）；Rust 客户端直接消费 `#[zbus::interface(proxy(...))]` 自动生成的强类型代理。
- **Go 客户端（Sentry）**：构建期由 `//contracts/dbus:dbus_introspect` 从 `zbus` trait 直接导出标准 freedesktop Introspection XML（零手写 XML），交通用 Bazel 规则 `//bazel/rules:dbus_go.bzl` 驱动上游 `dbus-codegen-go` 生成强类型 `godbus/dbus/v5` 客户端与信号解码器，由 `hostdev.DialP2pDbus` / `DbusErrToErrno` / `TakeUnixFD` / `TakeOptUnixFD` 统一管理鉴权、单例自愈、FIFO FD 安全信号派发与 `FD_CLOEXEC`。

| 接口与对象路径 | 消费双端 | 说明 |
|---|---|---|
| `dev.asl.Bluetooth1`（`/dev/asl/Bluetooth`） | Sentry `extensions/bluetooth` ↔ `BluetoothTrade` | 控制器管理与流建链控制面；实际 MGMT/ATT/RFCOMM/L2CAP 数据通道由 `SCM_RIGHTS` 传递 `SOCK_SEQPACKET` FD |
| `dev.asl.DisplayAgent1`（`/dev/asl/DisplayAgent`） | 客体 `asl-guest-agent` ↔ `DisplayTrade` `AgentBridge` | 输入法、光标/遮挡、双向剪贴板、输出管理、软键盘开关与防休眠 |
| `dev.asl.Tpm1`（`/dev/asl/Tpm`） | Sentry `extensions/vtpm` ↔ `TpmTrade` | TPM 2.0 原始帧透传及 D-Bus 字节数组（`ay`）热快照/恢复 |
| `dev.asl.Camera1`（`/dev/asl/Camera`） | Sentry `extensions/v4l2` ↔ `CameraTrade` | 虚拟摄像头列表、流启停、帧就绪与错误信号、跨进程 AHB 池注册 |
| `dev.asl.Codec1`（`/dev/asl/Codec`） | Sentry `extensions/v4l2` ↔ `CodecTrade` | `/dev/video32` 解码与 `/dev/video33` 编码控制、码流/帧队列与 AHB 池化交付 |

60/120 Hz 实时显示与渲染数据面（`KmsServer` 逐帧扫描输出、`InputHub` `evdev` 直投、`Kumquat` 3D 渲染环、`AhbPool` 侧通道）保留二进制 `SOCK_SEQPACKET`：真机 A-B-A 对照实测显示，将 `KmsServer` 迁至 D-Bus 会引入 `+0.35–1.10 ms` 逐帧回退（超过 0.3 ms 性能门禁），因此 `KmsServer` 保持 `contracts/abi/kms`。

---

## Protobuf 与二进制 ABI 契约

所有跨语言 Protobuf schema 统一放在 `contracts/proto/asl/`；Go、JVM、Python（`devtools/cli`）与 Rust 全部由 Bazel 从同一来源在输出树中生成，源码树零落盘，仓库亦无 `.pb.cc` 生成物。

### 二进制 ABI 契约与代码生成工具

跨组件二进制/线协议 ABI 统一维护在 `contracts/abi/{shim,hosted,netring,executor,kms,input}/`（共 **6 套**），由专用代码生成工具在构建期单向同步：

- **Go ↔ Kotlin**：`tools/gobind-bazel`（`-runtime-only` + `-libname`）+ `tools/goexport` 与 `//bazel/rules:gobind.bzl`（`gobind_runtime_java`、`gobind_native_library`、`gobind_android_library`）驱动多 Go 工种独立 `.so` 绑定并生成 `goasync` 协程适配器；
- **Rust ↔ Kotlin**：`tools/uniffi-bindgen` 驱动 9 个宿主原生 Rust 库生成私有 Kotlin 绑定；
- **Go ↔ Rust 二进制 ABI**：`tools/hosted-abi` 从 `contracts/abi/hosted`（Go 源）生成 Rust 常量与偏移核对；`tools/abi-codegen` 从 `contracts/abi/{shim,kms,input}`（Rust 源）生成 Go 常量与结构体。

```mermaid
flowchart TB
    Proto["contracts/proto/asl/<br/>唯一 Protobuf 契约源（输出树同源生成）"]
    Proto --> BazelGo["Go：protoc + protoc-gen-go"]
    Proto --> BazelJvm["JVM：protoc + grpc-java/kotlin"]
    Proto --> BazelPy["Python：protoc + pyi + grpclib"]
    Proto --> Prost["Rust：prost-build + 唯一 protoc"]
    BazelGo --> Core["//contracts/proto:hosted_go<br/>runtime/core/{engine,sentry}"]
    BazelJvm --> AndroidConsumers["runtime/core/android<br/>devtools/android"]
    BazelPy --> DevTools["devtools/cli<br/>Cosmo Python Fat APE"]
    Prost --> Rust["android/native · core/shim"]
```

- **Go（`//contracts/proto:hosted_go`）**：Bazel 通过 `//bazel/rules:go_proto.bzl` 直接调用固定版本 `protoc` 与 `protoc-gen-go` 生成 `contracts/proto/asl/hosted` Go 代码喂给 `rules_go`，由 `runtime/core/engine` 与 `runtime/core/sentry` 共用。
- **JVM / Kotlin（`//contracts/proto:proto_jvm`）**：`//bazel/rules:jvm_proto.bzl` 复用仓库唯一 `protoc`、gRPC Java 与 gRPC Kotlin 插件生成 `JavaInfo` 绑定，供 `//runtime/core/android` 与 `//devtools/android` 消费。
- **Python（`devtools/cli`）**：Bazel 从只读 `3rdparty/gvisor` 提取 `SandboxOptions` 原始描述符（`sandbox_options.binpb`），单次调用唯一 `@protobuf//:protoc` 与 `grpclib.plugin.main`，同时传入 `//contracts/proto:all_protos` 与 `--descriptor_set_in`，一次性产出全部 `*_pb2.py`、`*_pb2.pyi` 与 `*_grpc.py`（`DevToolsEdgeBase`/`DevToolsEdgeStub`），供 Fat APE 与 `mypy --strict` 消费。
- **Rust**：`framework/android/native` 与 `runtime/core/shim` 的 `build.rs` 调用 `prost-build` 并通过环境变量 `PROTOC` 使用 Bazel 提供的唯一预编译 `protoc`（禁止 `protoc-bin-vendored`），运行时只依赖 `prost`，不将 `protoc` 放进 APK。

工具版本分别由 [MODULE.bazel](../../../MODULE.bazel)、[bazel/toolchains/android_versions.bzl](../../../bazel/toolchains/android_versions.bzl)、[Cargo.lock](../../../Cargo.lock) 与 [uv.lock](../../../uv.lock) 固定。

| schema（位于 `contracts/proto/asl/`） | 消费端与职责 |
|---|---|
| `devtools/edge.proto` | Python（`devtools/cli`）/ JVM（`devtools/android`）；`DevToolsEdge` 双向流与 `runsc`/`display` 命令帧，见[启动握手与流协议](../devtools/protocol.md) |
| `hosted/bindings.proto` | Go / JVM / Python；`ExecRequest`、`ProcessList`、`MemoryUsage`（[容器内存用量](../kernel/capabilities.md#内存文件与用量)）、`ContainerStats`、`NetworkInterface`、`Route`、`ExecutorUsageSnapshot` 等共享结构 |
| `hosted/stream.proto` | Go / Rust（`framework/android/native`）；[`SharedReadableChannel`/`SharedWritableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) 的 `SOCK_SEQPACKET` 控制帧 |
| `hosted/trace.proto` | Go / JVM / Python；gVisor seccheck 事件会话配置 |
| `hosted/executor.proto` | Go / JVM / Rust（`runtime/core/shim`）；[Executor 引导、就绪与映射批次协议](executor-channel.md#引导消息与就绪握手) |
| `sandboxexec/proto/sandbox_options.proto`（`3rdparty/gvisor` 只读描述符） | Python（`devtools/cli`）；`devtools runsc sandboxexec --options` 的 textproto / 二进制解析 |
