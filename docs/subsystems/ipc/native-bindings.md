# 原生绑定边界与 Protobuf 契约

[文档目录](../../README.md) · [Binder 协议](binder.md) · [Executor 通道](executor-channel.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/gobind/` · `tools/gobind/` · `contracts/proto/` · `contracts/dbus/` · `contracts/abi/`

**ASL 在 Android 进程内按职责维护三套跨语言原生边界：`gobind`（Kotlin ↔ Go）、`UniFFI 0.33`（Kotlin ↔ Rust）与 `AIDL NDK Binder`（Sentry Go ↔ Executor Rust 直连）。** 跨语言复合消息由 `contracts/proto/` 单源生成，二进制线协议由 `contracts/abi/` 与 `contracts/aidl/` 单源维护。

共同边界原则：
- 标量与固定小对象直接传强类型；Go 纯值结构体标注 `//gobind:record` 按线性字节缓冲一次值传递。
- 跨 Go / Kotlin / Rust / Python / TypeScript 共享的结构使用 `contracts/proto/` 同源 Protobuf，不手写镜像 DTO。
- 阻塞、I/O 与可取消长等待一律映射为 Kotlin `suspend` 协程（Go 侧使用原生 `ctx context.Context`），不阻塞调用线程或 Binder 线程。
- OCI `config.json`、`daemon.json` 与 Room 参数快照保留 JSON 文本。

| 边界方案 | 服务角色 / 场景 | 异步与取消模型 | FD 与载荷策略 |
|---|---|---|---|
| `gobind`（JNA + KotlinPoet） | `EngineService`（`libasl.engine.so`）、`SentryService`（`libasl.sentry.so`）、`WebUiService`（`libasl.webui.so`）及任意 Go 角色 | 共享 `//framework/gobind/{go,kotlin}` 运行时；Go `context.Context` 双向映射 `suspend` 协程 | 标量直走寄存器，`record` 经 4 KB 池化帧原地编解码，`//gobind:direct` 支持零拷贝 `DirectByteBuffer`；FD 经 `int64` 显式移交 |
| `UniFFI 0.33`（10 个 Rust 库） | 5 个同步导出（`foundation/rust/jni`、`executor`、`graphics/rust/client`、`tpm`、`inference`）与 5 个 Tokio 异步导出（`audio`、`bluetooth`、`camera`、`codec`、`graphics/rust/server`） | 同步直调（`tpm`/`inference` 内置 Tokio）或 `async_runtime = "tokio"` 暴露 `suspend` 与事件流 | 强类型 record/enum 与 `&[u8]`/`&mut [u8]` 零拷贝；`ExecutorService` 经 `LibBinderNdk` 将 `AIBinder*` 转为 `IBinder` |
| `AIDL NDK Binder` | Sentry Go → Executor Rust（`IExecutor`） | 同步事务承载 `attach`/`createThread`/`filesUpdated`，`oneway` 承载进程名与优先级同步，不经 JVM | `contracts/aidl/executor/` 单源生成 C++ 绑定；复合消息走 PB bytes，FD 借用与回传详见 [Executor 通道](executor-channel.md#引导消息与就绪握手) |

```mermaid
flowchart TB
    Call["Kotlin / Go / Rust 跨语言边界"] --> Go["Kotlin ↔ Go<br/>gobind（JNA + KotlinPoet）<br/>libasl.{engine,sentry,webui}.so"]
    Call --> RustSync["Kotlin ↔ Rust（同步 UniFFI 0.33）<br/>foundation.jni · executor · graphics.client · tpm · inference"]
    Call --> RustAsync["Kotlin ↔ Rust（Tokio 异步 UniFFI 0.33）<br/>audio · bluetooth · camera · codec · graphics"]
    Call --> NdkB["Go ↔ Rust 直连（AIDL NDK Binder）<br/>BpExecutor ↔ BnExecutor（IExecutor）"]
    Proto["contracts/proto/"] --> Go & RustSync & RustAsync
    Abi["contracts/aidl/executor · contracts/abi/{go,rust}/*/"] --> Go & RustSync & RustAsync & NdkB
```

---

## Kotlin ↔ Go（`gobind` + JNA）

Go ↔ Kotlin 绑定采用与 `UniFFI 0.33` 同构的双 Action 代码生成管线（`tools/gobind/{go,kotlin}` + `//bazel/rules:gobind.bzl`），复用全仓统一锁定的 JNA `5.19.1` 传输层，零 `<jni.h>` 且零中间 Java 代码：

```mermaid
flowchart LR
    IRProto["contracts/proto/gobind/ir.proto<br/>:gobind_ir_go · :gobind_ir_java"] --> Extract & Codegen
    subgraph A1["Bazel Action 1 · Go（gobind_extract）"]
        Extract["//tools/gobind/go + //tools/goexport<br/>解析 rules_go .x 与 AST 导出指令"]
        GoC["固定 2 文件纯 C ABI 桥<br/>gobind_main.go（7 转发桩）· gobind_bridge.go"]
        IR["确定性 ir.pb"]
        Extract --> GoC & IR
    end
    subgraph A2["Bazel Action 2 · JVM（gobind_kotlin_codegen）"]
        Codegen["//tools/gobind/kotlin<br/>KotlinPoet 2.5.0"]
        KtSrc["纯 Kotlin .srcjar + consumer.pro"]
        Codegen --> KtSrc
    end
    IR --> Codegen
    GoRt["//framework/gobind/go（手写 Go）<br/>abi.h · sync.Pool 帧 · 原生字节序编解码"] --> So
    GoC --> So["go_binary(c-shared) + android_elf_audit<br/>libasl.{engine,sentry,webui}.so"]
    KtSrc --> KtLib["kt_android_library（strict_kotlinc_options）<br/>:engine_gobind · :sentry_gobind · :webui_gobind"]
    Rt["//framework/gobind/kotlin（手写 Kotlin）<br/>GoRuntime · GoCallFrame · GoBuffer · SystemCleaner.cleaner"] --> KtLib
```

### 双 Action 管线与显式导出指令

- **Action 1（`//tools/gobind/go`，Go）**：解析 `rules_go` `.x` 导出归档与 AST 导出注释，执行接口方向不动点分析，输出确定性 `ir.pb` 与 2 个 C ABI Go 桥文件（静态运行时由 `//framework/gobind/go` 提供）。仅修改 Go 函数体不改变 `ir.pb`，下游 Action 2 与 Kotlin 编译全量命中缓存。
- **Action 2（`//tools/gobind/kotlin`，JVM + KotlinPoet 2.5.0）**：读取 `ir.pb` 生成纯 Kotlin `.srcjar`（满足 `-Wextra -Werror`）与 `consumer.pro`，产出顶层函数、包级 JNA Direct Mapping、模块级 `GobindModule` 回调分派器、`data class`、`AutoCloseable` 句柄与原生接口。

| 导出指令 | 作用对象与约束 | 生成的 Kotlin 表面 |
|---|---|---|
| `//gobind:export` | 顶层函数、`interface` | 顶层函数（含 `ctx context.Context` 映射为 `suspend fun`）；Kotlin `interface`（自动判定 Go 代理或 Kotlin 回调） |
| `//gobind:object` | 有状态 `struct`（须 `*T` 传/返） | `class Foo : AutoCloseable`，单调原子句柄 + `reachabilityFence` 防并发回收，`close()` 同步释放 |
| `//gobind:record` | 纯值 `struct`（须值 `T` 传/返；支持原语、嵌套 `record` 与任意嵌套切片 `[]T ↔ List<T>`） | 纯 Kotlin `data class`（含 `encodedSize()`），经原生字节序 `GoCallFrame` 一次值传递 |
| `//gobind:direct <param>` | 仅同步顶层函数或 `object` 方法的 `[]byte` 入参 | 映射为可写 `DirectByteBuffer`；传裸 `Long` 地址给 Go `unsafe.Slice` 零拷贝访问，空缓冲传 `0L` |

### 共享运行时与多 Go 角色拆分

结合 Go `c-shared` 单进程单运行时约束与 Employee 单进程单角色架构，全仓支持任意数量的独立 Go 角色 `.so`：

#### 1. 双端模块与单库守卫

- **共享运行时**：全 APK 仅一份 `//framework/gobind/kotlin`（Kotlin）与 `//framework/gobind/go`（Go），共同复用 JNA `5.19.1`。
- **单进程单库守卫**：`GoRuntime.load(libName, dispatcher)` 不依赖 Android `Context`，同库幂等、跨库加载抛 `IllegalStateException`。各模块 `GobindModule` 在首次调用时惰性加载，同模块多包共享一个回调分派器。
- **独立角色库**：
  - `//runtime/engine/go` → `libasl.engine.so`（`:engine_gobind`，包 `com.github.asl.sys.engine.gobind`），不引入 gVisor 内核、`libbinder_ndk` 与 `libc++_shared.so`。
  - `//runtime/sentry/go` → `libasl.sentry.so`（`:sentry_gobind`，包 `com.github.asl.sys.sentry.gobind`），不引入 Moby、BuildKit 与 Containerd。

#### 2. 帧缓冲与符号边界

| 组件 | 职责与资源上限 |
|---|---|
| Kotlin 帧池（`GoCallFrame`） | 8 槽有界无锁池，每槽 4096 B（16 B 帧头 + 4080 B 内联区），全进程常驻 native 内存封顶 32 KB；配原生字节序 `GoBufferWriter`/`GoBufferReader` |
| Go 运行时符号 | 仅导出 7 个共享 C ABI 符号（回调初始化、内存分配/释放、句柄增减、取消与异步回包）；内部以 `sync.Pool` 复用 `*[4096]byte` `noscan` 缓冲 |
| JNA 回调注册 | Kotlin 全局仅注册 5 个静态 `Callback`（异步完成、取消、句柄释放、同步/异步回调），启用 `daemon=true, detach=false` 并在外层捕获 `Throwable` 防异常穿透 `libffi` |

#### 3. 跨语言 GC 句柄回收

- Go 持有 Kotlin 代理时挂 `runtime.AddCleanup` 释放句柄，每次回调返回后调用 `runtime.KeepAlive` 防止提前回收。
- Kotlin `Handle` 与 `GoProxy` 经 `//framework/foundation/kotlin` 的 `SystemCleaner.cleaner` 兜底释放 Go 句柄：API 33+ 委托系统 `android.system.SystemCleaner.cleaner()`；API 29–32 使用 `ReferenceQueue` + `PhantomReference` + `GcSentinel` 唤醒 `Dispatchers.IO` 排空，零常驻阻塞线程且表空时自动撤防。

### 传输分配策略与双向协程不变量

| 调用通道 | 传输与分配策略 |
|---|---|
| Kotlin → Go 同步 | 返回状态直走寄存器，标量读写 16 B 帧头（零堆分配）；变长载荷 ≤ 4080 B 原地读写内联区（零 `C.malloc`），超出走确定性分配并在 `finally` 释放 |
| Kotlin → Go 异步（`ctx`） | 入场返回错误指针（成功为 `0L`），入参帧在挂起前 100% 归还；完成回调经寄存器直返标量，字符串/字节数组零拷贝传裸指针，`record` 经池化缓冲原地解码 |
| Go → Kotlin 回调 | 0/1 标量直走寄存器，单字符串/切片传裸指针，多参或 `record` 借用 `sync.Pool` 4 KB 帧；同步输出 ≤ 4080 B 原地写回，异步完成标量直走寄存器 |

双向 `context.Context` ↔ `suspend` 协程遵守七条安全不变量（由宿主 JNA 集成测试与运行时单测持续回归）：

1. **双向无条件入场**：`awaitGoCall` 与 Go → Kotlin `suspend` 回调不在入场前因预取消短路；Go 业务层在调用前检查 `ctx.Err()`，一旦入场即保证 Kotlin 以 `CoroutineStart.UNDISPATCHED` 完成 FD 接管与关闭，杜绝 FD 泄漏。
2. **登记顺序与线程隔离**：先登记在途调用再调 Go 入场，返回后再挂取消钩子；句柄返回值附取消回收回调。完成回调在栈帧内解码后不直接同步运行 `Unconfined` 业务协程，必要时切回 `Dispatchers.IO`；仅 `context.Canceled` 映射为 `CancellationException`，超时保持为 `GoException`。
3. **回调槽位防死锁**：Kotlin 回调先入表再于 `Dispatchers.IO` 以 `CoroutineStart.UNDISPATCHED` 启动，并在 `finally` 移除；启动前异常同步返回错误码，让 Go 立即清理等待槽。
4. **取消竞态保留成功值**：Go 发出取消后继续等待 Kotlin `finally` 完成并回包；若回包为成功则优先返回成功值，避免竞态泄漏 FD 或 `SpawnedExecutor`。
5. **全路径 panic 捕获与 fail-fast**：所有 Go `//export` 入口统一捕获 panic 并转为 `GoException`（经 `BinderRpc` 映射为 `IllegalStateException`）；无 `error` 返回值的同步 Kotlin 回调抛异常时，Go 显式 panic 而不返回零值。
6. **多接口参数原子提交**：Kotlin 最后一步才登记回调句柄，Go 入口在所有前置校验通过后才提交所有权；任意前置失败或 panic 均立即回滚释放句柄。
7. **空值防护与热路径边界**：Go 返回 `(nil, nil)` 对象或接口统一报错；空原生地址短路返回静态空 `ByteBuffer` 避开 Debug CheckJNI 崩溃。瞬时查询、信号与非阻塞流建链保持同步；`IExecutor` 控制调用直连 NDK Binder，资源 FD 打开经 `SentryService` 同进程 `Dispatchers.IO` 协程完成。

### 入口与角色方法契约

#### `sentry.Boot` 与 `Sentry`

`sentry.Boot`（位于 `runtime/sentry/go/pkg/roles/sentry`，Kotlin 顶层 `suspend fun boot(...)`）一次传入 `ctx`、`containerID`、`dataDir`、OCI `specJSON`、编码 `Rootfs` bytes、`hostFontImagesJSON`、可选 `caCertsPEM` 与 `SentryHostProxy`。

`SentryHostProxy` 包装本 Employee 的 `EmployeeHost` 与进程内 `USBHost`：`SpawnExecutor`、`EnsureSingleton`、`OpenAssetSlice`（返回 `AssetSlice{FD, Offset, Length, Errno}`）与 `OpenUSBDevice` 为 `suspend fun`，`ContainerExited` 与 `ReleaseUSBLease` 为同步；`SpawnedExecutor` 的 `ID`/`TakeBinder` 同步、`Detach`/`Abort` 为 `suspend`。Supervisor 重启认养后经 `SwapHost` 替换 host。OCI root/bind 由 Sentry 内 decorfs 直接装配，见 [decorfs](../decorfs/overview.md)。

| 方法分组 | 典型方法与调用模式 | 参数与返回契约 |
|---|---|---|
| 状态快照 | `State`（同步） | 同一锁内按值返回 `//gobind:record` `StateSnapshot`（`status`、`exitCode`），Kotlin 直接构造 `SentryState` |
| 容器与子容器生命周期 | `Start` / `Restore` / `Checkpoint` / `Pause` / `Resume` / `Stop` / `WaitDone` / `TrimIdleExecutors`；`CreateSubcontainer` / `StartSubcontainer` / `WaitSubcontainer` / `DestroySubcontainer`（均 `suspend`） | 根容器启停、恢复与空闲池回收；子容器传 `containerID`、`specJSON`、`Rootfs` bytes、可选 `pidTargetID`/`ipcTargetID` 与 stdio FD，`WaitSubcontainer` 返回退出码 |
| 进程与 exec | `Exec`、`Processes`、`Stats`、`MemoryUsage`（`suspend`）；`ExecSession.WaitExit`（`suspend`）、`Signal` / `SignalForeground`（同步） | 使用 `bindings.proto` 编码字节（`ExecRequest`/`ProcessList`/`ContainerStats`/`MemoryUsage`）；`Processes` 复用 gVisor `control.Processes` 不暂停 guest |
| cgroup 与文件 | `ReadCgroupControl` / `WriteCgroupControl` / `UpdatePidsLimit`；`StatPath` / `ArchivePath` / `ExtractToDir`（均 `suspend`） | cgroup 传字符串与 `int64`（见[cgroup 控制](../kernel/capabilities.md#cgroup-控制)）；文件操作移交管道 FD 与 `ExtractOptions` bytes，返回 `PathStat` / `FileOpResult` bytes |
| 流式导出与跟踪 | `ReadFile` / `DumpStacks` / `Profile` / `MetricMetadata` / `ExportMetrics` / `TraceMetadata` / `StreamTrace`（同步建链）；`CreateTrace` / `ListTrace` / `DeleteTrace`（同步） | 流式方法返回 `//gobind:record` `StreamDescriptors`，由 Kotlin 构造 [`SharedReadableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel)；trace 使用 `trace.proto` |
| 网络与转发 | `Connect` / `Redirect` / `AddNetworkInterface` / `RemoveNetworkInterface` / `AddRoute` / `RemoveRoute`（`suspend`）；`SetNetworkBinding(pinned, handle)`（同步） | `Connect` 连上后交付 Unix socket FD；网卡传 `NetworkInterface` bytes 与三枚 `netring` FD（出错时 Go 全关闭），路由传 `Route` bytes；`SetNetworkBinding` 更新容器多网络绑定（见[容器网络](../kernel/network.md)） |
| 能力与诊断 | `SwapHost`、`Signal`、`SignalForeground`、`ExecutorUsage`、`CPUFeatures`、`SyscallCompatibility`、`SetLogLevel`、`USBDeviceAttached`、`USBDeviceDetached`（同步）；`UpdateCACerts`（`suspend`） | 返回 `ExecutorUsageSnapshot`、`CpuFeatures`、`SyscallCompatibility` 编码字节；`UpdateCACerts` 接收宿主机 CA PEM 字节并原子刷新 `/mnt/asl/run/ssl/ca-certificates.crt`；`USBDeviceAttached`/`USBDeviceDetached` 以纯值 `//gobind:record` `USBDeviceSnapshot` 同步推送 USB 热插拔事件 |

#### `engine.Start`

`engine.Start`（位于 `runtime/engine/go`，Kotlin 顶层 `suspend fun start(...)`）在 `engine` 进程启动 dockerd，见[容器引擎](../engine/overview.md)。入参包含 `ctx`、`root`（`<dataDir>/engine`）、`dataDir`、`apiSocket`、逗号分隔的 `platformList`（`linux/arm64,linux/amd64,linux/386`）、启动期 `caCertsPEM` 与 `Host`（`EngineContainerHost`）。

返回的 `*engine.Daemon` 暴露：
- **`suspend` 方法**：`Stop`、`ReadConfig`、`UpdateConfig`、`ProbeRegistry`。
- **同步方法**：`ContainerExited`、`SetContainerNetworkBinding(containerID, pinned, handle)`、`SocketPath`。

`engine.Host` 中仅 `Signal`、`SignalForeground` 与 `DestroyContainer` 为同步回调；其余容器生命周期、cgroup、网络路由、连接转发、exec、统计与文件归档回调均为带 `ctx` 的 `suspend` 方法。Kotlin 在挂起前以 `CoroutineStart.UNDISPATCHED` 同步 `adoptFd` 接管 FD；Go ↔ Go 共享的 Protobuf 载荷经 `SentryControl` 以 `ByteArray` 零解包透传。

### 日志与 JSON 保留边界

Android 侧业务 Go 日志统一经 `framework/foundation/go/logcat` 写入 logcat（Sentry 标签 `Sentry`，dockerd 标签 `dockerd`），不走 Kotlin 回调。业务 `c-shared` 库经 `init_deps = ["//framework/foundation/go/logcat/stdioinit"]` 在启动时重定向 Go stdout/stderr 与标准 `log` 包至 logcat `GoLog` 标签，不影响宿主单测与独立 CLI。

JSON 仅用于文本与配置边界：OCI `config.json` / `specJson`、Room `EmployeeStore.arguments_json`（其中 `Rootfs` 以 Base64 保存）、Docker `daemon.json` 与镜像源探测结果，以及 `runsc state`/`list` 的 stdout 输出。rootfs 是调用方事先准备的[执行输入](../kernel/assets-and-rootfs.md)，绑定层不安装程序也不读取 App 示例资源。

---

## Kotlin ↔ Rust（`UniFFI 0.33` 与 `AIDL NDK Binder`）

全部 **10 个**宿主原生 Rust 库由 Bazel 驱动 `uniffi-bindgen`（`0.33.0`）在输出树生成私有 Kotlin 绑定（由同域 Kotlin 模块封装或受控转出）。Android NDK 系统库的 JNA 绑定统一收口在 `//framework/foundation/kotlin` 的 `com.github.asl.foundation.os` 子包：`LibBinderNdk` 封装 `libbinder_ndk.so`，`LibAndroid` 封装 `libandroid.so`。Go 与 Rust 均零 `<jni.h>`，共用 JNA `5.19.1` 运行时。

### 同步导出（5 个库：3 个零 Tokio + 2 个内置 Tokio）

| 原生库与所属域 | 主要对象与方法 | 所有权与线程模型 |
|---|---|---|
| `framework/foundation/rust/jni`（`libasl.foundation.jni.so`） | `NativeSharedReader` / `NativeSharedWriter` / `openSharedByteStreamPair`；`NativeUnixSocket` / `NativeUnixServerSocket` | 零 Tokio；供 `framework/foundation/kotlin` 懒加载，`&[u8]`/`&mut [u8]` 零拷贝，详见[共享内存字节通道](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) |
| `runtime/executor/rust`（`libasl.executor.so`，`ExecutorService`） | `createExecutorBinder(maxThreads, trustedUid, cacheDir)` → `+1` `AIBinder*`；`IExecutor` `BnExecutor` | 零 Tokio；经 `LibBinderNdk` 转为 `IBinder` 交由 Sentry Go `BpExecutor` 独占接管，详见 [Executor 通道](executor-channel.md#引导消息与就绪握手) |
| `runtime/graphics/rust/client`（`libasl.graphics.client.so`，显示客户端） | `DisplayInputClient`（含 `shutdown()`）与结构化值类型（`ImeViewport`/`CursorSpan`/`SafeInsets`/`TouchMode` 等） | 零 Tokio；独立 `ALooper` 线程处理原生触控、按键与 `GameTextInput`，经 `SOCK_SEQPACKET` 直发至 `GraphicsService` `InputHub` |
| `runtime/tpm/rust`（`libasl.tpm.so`，`TpmService`） | `NativeTpmSession`（`open`/`shutdown`）；同步回调 `TpmStateStore`（`load`/`store`/`delete`/`sealCheckpoint`/`unsealCheckpoint`） | 单容器独占进程，内置单线程 Tokio 承载 `dev.asl.Tpm1` P2P D-Bus；经同步回调委托 Kotlin `EncryptedTpmStateStore` 加解密，见[虚拟 TPM 2.0](../devices/tpm.md) |
| `runtime/inference/rust`（`libasl.inference.so`，`InferenceService`） | `openInferenceServer`、`NativeInferenceServer`（`bindContainer`/`unbindContainer`/`isIdle`/`trim`/`capabilities`/`shutdown`） | 同步 UniFFI，内置 2 线程 Tokio 运行时承载每容器 KServe v2 gRPC 与 `dev.asl.Inference1`/`Shm1` P2P D-Bus，见[加速推理](../inference/overview.md) |

### Tokio 异步导出（5 个库，`async_runtime = "tokio"`）

| 原生库与所属角色 | 主要对象与方法 | 所有权与线程模型 |
|---|---|---|
| `runtime/audio/rust`（`libasl.audio.so`，`AudioService`） | `AudioServer`（`open`/`isIdle`/`nextActivity`/`setFocus`/`setCaptureAuthorized`/`shutdown`）；回调 `AudioCallbacks` | `open`/`shutdown` 经 `spawn_blocking` 进入 PulseAudio 主循环；焦点与采集授权无锁原子更新并唤醒 `WakeEvent`，见[音频子系统](../media/audio.md) |
| `runtime/bluetooth/rust`（`libasl.bluetooth.so`，`BluetoothService`） | `NativeBluetoothSession`、`NativeStreamHandle` 与异步回调 `BluetoothHost` | P2P D-Bus（`dev.asl.Bluetooth1`）与流中继运行在 Tokio；全部 BlueZ 5.88 对象运行在唯一 `asl-bt-reactor` 线程，原生 FD 不越界至 Kotlin，见[虚拟蓝牙](../devices/bluetooth.md) |
| `runtime/graphics/rust/server`（`libasl.graphics.so`，`GraphicsService`） | `NativeGraphicsSession`（`open`/`gpuInfo`/`openInputChannel`/`attachWindow`/`detachWindow`/视口与剪贴板/`nextGraphicsEvent`/`shutdown`） | 窗口附着/分离投递至 `asl-vsync` 线程等回执；`KmsServer` 与 `AgentBridge` 事件经 `mpsc` 以 `suspend` 回传，见[图形架构](../graphics/architecture.md) |
| `runtime/codec/rust`（`libasl.codec.so`，`CodecService`） | `NativeCodecSession`（`open`/`isIdle`/`nextCodecEvent`/`nextVideoCommand`/`videoFillInputBuffer`/`videoCompleteCommand`/`videoOn*`/`shutdown`） | 解码命令经 `&mut [u8]` 零拷贝直填 `MediaCodec` `DirectByteBuffer`；编码由每实例独立 NDK `AMediaCodec` GL 线程执行，见[硬件视频编解码](../media/codec.md) |
| `runtime/camera/rust`（`libasl.camera.so`，`CameraService`） | `NativeCameraSession`（`open`/`onCpuFrame`/`updateStreamTransform`/`reportStreamError`/`activeStreamCount`/`shutdown`）；异步回调 `CameraHost` | P2P D-Bus（`dev.asl.Camera1`）运行在 Tokio，异步回调 Kotlin 启停流；CPU 通路零拷贝写入 `memfd`，HW 通路维护独立 GL 线程，见[摄像头子系统](../media/camera.md) |

除轻量的 `libasl.foundation.jni.so`（全部错误经强类型 UniFFI 异常上抛）外，其余业务 Rust 库均在加载时初始化 Android logcat 后端，不经回调回传日志。UniFFI 错误通过 `#[derive(uniffi::Error)]` 映射为强类型 Kotlin 异常，NDK Binder 通过 `ndk::ScopedAStatus` 返回明确状态。

---

## P2P D-Bus 控制面契约（`contracts/dbus/`）

非实时跨进程控制面统一使用无 `dbus-daemon` 的点对点 D-Bus（`AF_UNIX SOCK_STREAM` + SASL `EXTERNAL`/`ANONYMOUS` 鉴权 + 原生 `SCM_RIGHTS` FD 传递），以 `contracts/dbus/`（Rust `zbus 6.7.0` `#[zbus::interface]`，共 **7 模块 / 8 接口**）为唯一定义源：

- **Rust 服务端与客户端**：共用 `//framework/dbus`（`P2pDbusServer`、`AuthMode` 与 `Errno` ↔ `dev.asl.Error.<NAME>` 双向映射）；Rust 客户端直接使用 `#[zbus::interface(proxy(...))]` 生成的代理。
- **Go 客户端（Sentry）**：构建期由 `//contracts/dbus:dbus_introspect` 从 `zbus` trait 导出标准 freedesktop Introspection XML，再经 `//bazel/rules:dbus_go.bzl` 驱动 `dbus-codegen-go` 生成强类型 `godbus/dbus/v5` 客户端。运行期由 `hostdev` 统一管理鉴权、单例自愈、FIFO FD 信号派发与 `FD_CLOEXEC`。

| 接口与对象路径 | 消费双端 | 说明 |
|---|---|---|
| `dev.asl.Bluetooth1`（`/dev/asl/Bluetooth`） | Sentry `extensions/bluetooth` ↔ `BluetoothService` | 控制器管理与流建链控制面；实际 MGMT/ATT/RFCOMM/L2CAP 数据通道经 `SCM_RIGHTS` 传递 `SOCK_SEQPACKET` FD |
| `dev.asl.GraphicsAgent1`（`/dev/asl/GraphicsAgent`） | 客体 `asl-guest-agent` ↔ `GraphicsService` `AgentBridge` | 输入法、光标与遮挡、双向剪贴板、输出管理、软键盘开关与防休眠 |
| `dev.asl.Tpm1`（`/dev/asl/Tpm`） | Sentry `extensions/vtpm` ↔ `TpmService` | TPM 2.0 原始帧透传及字节数组（`ay`）热快照与恢复 |
| `dev.asl.Camera1`（`/dev/asl/Camera`） | Sentry `extensions/v4l2` ↔ `CameraService` | 虚拟摄像头列表、流启停、帧就绪与错误信号、跨进程 AHB 池注册 |
| `dev.asl.Codec1`（`/dev/asl/Codec`） | Sentry `extensions/v4l2` ↔ `CodecService` | `/dev/video32` 解码与 `/dev/video33` 编码控制、码流/帧队列与 AHB 池化交付 |
| `dev.asl.Inference1`（`/dev/asl/Inference`） | Sentry `boot/inference` ↔ `InferenceService` | 容器启动握手（`Attach()`），将活动连接登记到宿主推理服务的每容器 D-Bus 桥 |
| `dev.asl.Shm1`（`/dev/asl/Shm`） | 宿主角色（如 `InferenceService`）→ Sentry `hostdev.ShmExporter` | 通用 `/dev/shm/<key>` 共享内存查表请求（`Lookup(req_id, key)`） |
| `dev.asl.ShmSink1`（`/dev/asl/ShmSink`） | Sentry `hostdev.ShmExporter` → 宿主角色 | 与 `Shm1` 配对的回送通道（`Deliver(req_id, fd)`），同步回传宿主 `memfd` 并传播 `dev.asl.Error.*` 状态 |

60/120 Hz 实时显示与渲染数据面（`KmsServer` 逐帧扫描输出、`InputHub` `evdev` 直投、`Kumquat` 3D 渲染环、`AhbPool` 侧通道）采用二进制 `SOCK_SEQPACKET`（`contracts/abi/rust/kms` 等），满足 0.3 ms 逐帧延迟门禁；实测在逐帧扫描输出上使用 D-Bus 会引入 0.35–1.10 ms 额外延迟。

---

## Protobuf 与二进制 ABI 契约

跨语言运行期 Protobuf schema 统一维护在 `contracts/proto/asl/`，通用 `gobind` IR 与 WebView gRPC 帧协议分别位于 `contracts/proto/gobind/ir.proto` 与 `contracts/proto/grpcjsb/frame.proto`。Go、JVM、Python、TypeScript 与 Rust 全部由 Bazel 从同一来源在输出树生成，源码树零落盘。

### 二进制 ABI 契约与代码生成工具

跨组件二进制/线协议 ABI 统一维护在 `contracts/aidl/executor/`、`contracts/abi/go/{hosted,netring}/` 与 `contracts/abi/rust/{input,kms,shim}/`（共 **6 套**），构建期单向同步：

- **Go ↔ Kotlin**：`contracts/proto/gobind/ir.proto` + `tools/gobind/{go,kotlin}` + `framework/gobind/{go,kotlin}` + `tools/goexport` + `//bazel/rules:gobind.bzl`。
- **Rust ↔ Kotlin**：`tools/uniffi-bindgen` 驱动 **10 个**宿主原生 Rust 库生成私有 Kotlin 绑定。
- **Go ↔ Rust 二进制 ABI**：`tools/hosted-abi` 从 `contracts/abi/go/hosted` 生成 Rust 常量与偏移核对；`tools/abi-codegen` 从 `contracts/abi/rust/{shim,kms,input}` 生成 Go 常量与结构体。

```mermaid
flowchart TB
    Proto["contracts/proto/<br/>唯一 Protobuf 契约源（输出树同源生成）"]
    Proto --> BazelGo["Go：protoc + protoc-gen-go"]
    Proto --> BazelJvm["JVM：protoc + grpc-java/kotlin"]
    Proto --> BazelTs["TypeScript：ts_proto_library"]
    Proto --> BazelPy["Python：protoc + pyi + grpclib"]
    Proto --> Prost["Rust：prost-build / tonic + 唯一 protoc"]
    BazelGo --> Core["//contracts/proto:hosted_go<br/>runtime/engine/go · runtime/sentry/go"]
    BazelJvm --> AndroidConsumers["runtime/sentry/kotlin · runtime/engine/kotlin<br/>devtools/kotlin · app/base · framework/grpcjsb"]
    BazelTs --> WebConsumers["framework/grpcjsb/ts · Dashboard WebUI"]
    BazelPy --> DevTools["devtools/python/cli<br/>Cosmo Python Fat APE"]
    Prost --> Rust["foundation/rust/jni · runtime/executor/rust · runtime/inference/rust"]
```

- **Go（`//contracts/proto:hosted_go`）**：`//bazel/rules:go_proto.bzl` 调用固定版本 `protoc` 与 `protoc-gen-go`，供 `runtime/engine/go` 与 `runtime/sentry/go` 共用。
- **JVM / Kotlin**：`//bazel/rules:jvm_proto.bzl` 生成纯 Protobuf 的 `hosted_jvm`、`grpcjsb_jvm`（零 gRPC 传递依赖）与含 gRPC Stub 的 `devtools_jvm`、`dashboard_jvm`、`dashboard_display_jvm`。
- **TypeScript**：`//bazel/rules:ts.bzl`（`ts_proto_library`）生成 `grpcjsb_ts`、`dashboard_ts` 与 `dashboard_display_ts`，供 WebView 桥与仪表盘前端消费。
- **Python（`devtools/python/cli`）**：Bazel 经 `@gvisor_sandbox_options//:sandbox_options.pb.go` 提取 `sandbox_options.binpb`，与 `//contracts/proto:all_protos` 一次调用 `protoc` 和 `grpclib` 插件，产出全部 `*_pb2.py`、`*_pb2.pyi` 与 `*_grpc.py`。
- **Rust**：`framework/foundation/rust/jni`、`runtime/executor/rust` 与 `runtime/inference/rust` 在构建期调用 `prost-build`/`tonic` 并使用 Bazel 唯一预编译 `protoc`（运行时仅含 `prost`）。

工具版本由 [MODULE.bazel](../../../MODULE.bazel)、[bazel/toolchains/android_versions.bzl](../../../bazel/toolchains/android_versions.bzl)、[Cargo.lock](../../../Cargo.lock) 与 [uv.lock](../../../uv.lock) 锁定。

| schema 路径 | 消费端与职责 |
|---|---|
| `contracts/proto/asl/devtools/edge.proto` | Python / JVM；`DevToolsEdge` 双向流与 `runsc`/`display` 命令帧，见[启动握手与流协议](../devtools/protocol.md) |
| `contracts/proto/asl/hosted/bindings.proto` | Go / JVM / Python；`ExecRequest`、`ProcessList`、`MemoryUsage`、`ContainerStats`、`NetworkInterface`、`Route`、`ExecutorUsageSnapshot` 等共享结构 |
| `contracts/proto/asl/hosted/stream.proto` | Go / Rust（`foundation/rust/jni`）；[`SharedReadableChannel`/`SharedWritableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) 控制帧 |
| `contracts/proto/asl/hosted/trace.proto` | Go / JVM / Python；gVisor seccheck 事件会话配置 |
| `contracts/proto/asl/hosted/executor.proto` | Go / JVM / Rust（`runtime/executor/rust`）；[Executor 引导、就绪与映射批次协议](executor-channel.md#引导消息与就绪握手) |
| `contracts/proto/asl/dashboard/{dashboard,display}.proto` | JVM / TypeScript；仪表盘状态查询、引擎配置/探测、视口控制与显示状态服务（`DisplayBridgeService`） |
| `contracts/proto/gobind/ir.proto` | Go / JVM；双 Action `gobind` 中间表示契约，独立于 `asl/**` 与 `:all_protos` |
| `contracts/proto/grpcjsb/frame.proto` | JVM / TypeScript；通用 WebView gRPC 二进制多路复用帧协议（`ClientFrame`/`ServerFrame`） |
| `sandboxexec/proto/sandbox_options.proto`（`@gvisor_sandbox_options` 只读描述符） | Python（`devtools/python/cli`）；`devtools runsc sandboxexec --options` 解析 |
