# 原生绑定边界与 Protobuf 契约

[文档目录](../../README.md) · [Binder 协议](binder.md) · [Executor 通道](executor-channel.md) · [总体架构](../../architecture/overview.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/gobind/` · `tools/gobind/` · `contracts/proto/` · `contracts/dbus/` · `contracts/abi/` · `contracts/aidl/executor/`

**ASL 在不同语言之间统一采用四套单源契约机制，全部由编译期自动生成代码：`gobind`（Kotlin ↔ Go）、`UniFFI 0.33`（Kotlin ↔ Rust）、`AIDL NDK Binder`（Sentry Go 端直连 Executor Rust 端）以及点对点 `P2P D-Bus`（非实时扩展服务的控制面）。** 跨语言复合消息全部由 `contracts/proto/` 同源生成，二进制线协议由 `contracts/abi/` 与 `contracts/aidl/executor/` 单源维护；全仓 Go 和 Rust 代码都不手写 `<jni.h>`，底层共用版本锁定的 JNA `5.19.1` 传输层。

```mermaid
flowchart TB
    Call["Kotlin · Go · Rust 跨语言边界"] --> Go["Kotlin 与 Go：gobind + JNA（libasl.engine · sentry · webui）"]
    Call --> RustSync["Kotlin 与 Rust（同步 UniFFI 0.33）：foundation.jni · executor · graphics.client · tpm · inference"]
    Call --> RustAsync["Kotlin 与 Rust（异步 Tokio UniFFI 0.33）：audio · bluetooth · camera · codec · graphics"]
    Call --> NdkB["Go 与 Rust 直连（AIDL NDK Binder）：BpExecutor 与 BnExecutor"]
    Call --> Dbus["非实时控制面（P2P D-Bus）：zbus 单源 7 模块 8 接口"]
    Proto["contracts/proto/（9 份单一源 schema）"] --> Go & RustSync & RustAsync
    Abi["contracts/aidl/executor · contracts/abi/{go,rust}/"] --> Go & RustSync & RustAsync & NdkB
```

共同的边界原则：基础标量和 `//gobind:record` 纯值结构直接传强类型；跨语言复合消息统一走 `contracts/proto/`，不手写镜像 DTO；凡是会阻塞、涉及 I/O 或需要取消的等待操作，一律映射成 Kotlin `suspend` 协程和 Go `context.Context`；OCI `config.json`、`daemon.json` 与 Room 参数快照继续保留 JSON 文本。

| 边界方案 | 适用 Employee / 场景 | 异步与取消模型 | FD 与载荷策略 |
|---|---|---|---|
| `gobind`（单向 JNA + KotlinPoet） | `EngineService`（`libasl.engine.so`）、`SentryService`（`libasl.sentry.so`）、`WebUiService`（`libasl.webui.so`） | 共享 `//framework/gobind/{go,kotlin}`；Go `context.Context` 与 Kotlin `suspend` 双向映射；Android 挂 `QueuedWork.queue` `eventfd` 零新增线程收事件 | 标量走寄存器，同步 `record` 经 4 KiB 池化帧原地编解码，`//gobind:direct` 支持同步可写 `DirectByteBuffer`，`//gobind:owned`（`OwnedNativeBuffer`）支持同步/异步双向零拷贝；FD 经 `int64` 显式移交 |
| `UniFFI 0.33`（10 个 Rust 库） | 5 个同步导出（3 个无 Tokio + 2 个内置 Tokio）与 5 个异步 Tokio 导出 | 同步直调，或通过 `async_runtime = "tokio"` 暴露 `suspend` 与事件流 | 强类型 record/enum 与 `&[u8]` / `&mut [u8]` 零拷贝；`ExecutorService` 经 `LibBinderNdk` 将 `AIBinder*` 转为 `IBinder` |
| `AIDL NDK Binder` | Sentry（Go）-> Executor（Rust）（`IExecutor`） | 同步事务承载 `attach`、`createThread`、`filesUpdated`，`oneway` 承载名称与优先级同步 | 单源 `.aidl` 生成 C++ 绑定；复合消息走 PB bytes，FD 借用与回传见 [Executor 通道](executor-channel.md#引导消息与就绪握手) |
| `P2P D-Bus`（`zbus 6.7.0`） | Sentry（Go）<-> 宿主扩展（Rust）（8 个接口） | 无需 `dbus-daemon`，点对点 `AF_UNIX` + `SASL` | Rust `zbus` 单源定义，构建期自动内省生成 Go 客户端，支持原生 `SCM_RIGHTS` FD 传递 |

---

## Kotlin ↔ Go（`gobind` + JNA）

Go 与 Kotlin 的绑定采用两步 Bazel 代码生成管线（`tools/gobind/{go,kotlin}` + `//bazel/rules:gobind.bzl`），生成物全部留在输出树，不写入源码目录，也不经过任何中间 Java 代码：

```mermaid
flowchart LR
    IRProto["contracts/proto/gobind/ir.proto"] --> Extract & Codegen
    subgraph A1["Bazel Action 1 · Go（gobind_extract）"]
        Extract["tools/gobind/go + tools/goexport：解析 .x 与 AST 指令"]
        GoC["生成 2 文件纯 C ABI 桥（gobind_main · gobind_bridge）"]
        IR["确定性 ir.pb"]
        Extract --> GoC & IR
    end
    subgraph A2["Bazel Action 2 · JVM（gobind_kotlin_codegen）"]
        Codegen["tools/gobind/kotlin（KotlinPoet 2.5.0）"]
        KtSrc["纯 Kotlin .srcjar + consumer.pro"]
        Codegen --> KtSrc
    end
    IR --> Codegen
    GoRt["framework/gobind/go（无界事件队列 · eventfd · runtime.Pinner · sync.Pool 帧）"] --> So["go_binary(c-shared) + ELF 审计"]
    GoC --> So
    KtSrc --> KtLib["kt_android_library（engine · sentry · webui_gobind）"]
    Rt["framework/gobind/kotlin（GoRuntime · GoEventLoop · OwnedNativeBuffer · GoCallFrame · SystemCleaner）"] --> KtLib
```

只要不改动导出签名、只修改 Go 函数体，`ir.pb` 就不会变，下游 Action 2 和 Kotlin 编译都能全量命中缓存。

### 显式导出指令与独立原生库

| 导出指令 | 作用对象与约束 | 生成的 Kotlin 表面 |
|---|---|---|
| `//gobind:export` | 顶层函数、`interface` | 顶层函数（带 `ctx context.Context` 时映射为 `suspend fun`）；Kotlin `interface`（自动判定为 Go 代理或 Kotlin 回调） |
| `//gobind:object` | 有状态 `struct`（须按指针 `*T` 传入/返回） | `class Foo : AutoCloseable`，单调原子句柄 + `reachabilityFence` 防止并发回收，`close()` 同步释放 |
| `//gobind:record` | 纯值 `struct`（须按值 `T` 传入/返回；支持嵌套 `record` 与切片） | 纯 Kotlin `data class`（含 `encodedSize()`），通过原生字节序 `GoCallFrame` 一次值传递 |
| `//gobind:direct {param}` | 仅限同步顶层函数或 `object` 方法的 `[]byte` 入参 | 映射为可写 `DirectByteBuffer`，传裸 `Long` 地址给 Go `unsafe.Slice` 零拷贝访问，空缓冲传 `0L` |
| `//gobind:owned {param}` / `//gobind:owned return` | 顶层函数与 `object` 方法的 `[]byte` 入参或返回值（支持同步与 `suspend` 异步；不可与 `//gobind:direct` 同用于同一参数） | 映射为 `OwnedNativeBuffer : AutoCloseable`；入参引用计数保活至 Go 调用结束，返回经 Go `runtime.Pinner` 零拷贝钉住，含别名重叠检测防 UAF 与 `SystemCleaner` 兜底回收 |

由于 Go `c-shared` 限制单个进程只能运行一份 Go 运行时，且 Employee 架构本身也是“单进程单 `EmployeeType`”，全 APK 共享唯一一份 `//framework/gobind/{go,kotlin}` 运行时。初始化时由 `GoRuntime.load(libName, dispatcher)` 做“单进程单库”守卫：加载同一个库是幂等的，在同一进程加载第二个库会直接抛出 `IllegalStateException`：

- `//runtime/engine/go` -> `libasl.engine.so`（`:engine_gobind`，包 `com.github.asl.sys.engine.gobind`），不引入 gVisor、`libbinder_ndk` 与 `libc++_shared.so`。
- `//runtime/sentry/go` -> `libasl.sentry.so`（`:sentry_gobind`，包 `com.github.asl.sys.sentry.gobind`），不引入 Moby、BuildKit 与 Containerd。
- `//app/webui/go` -> `libasl.webui.so`（`:webui_gobind`，包 `com.github.asl.rosetta.webui.gobind`），运行在独立 `:webui` 进程，承载宿主原生管理界面与反代后端。

### 单向事件泵、帧池、零拷贝与双向协程安全不变量

- **零反向 JNA 回调与零新增线程事件泵**：整个桥接层仅导出 **10 个**单向 C ABI 符号（`gobind_init_events`、`gobind_drain_events`、`gobind_shutdown_events`、`gobind_release_pin`、`gobind_free`、`gobind_alloc`、`gobind_release_handle`、`gobind_clone_handle`、`gobind_cancel_go_call`、`gobind_complete_kotlin_call`），**零**反向 JNA `Callback` / `libffi` closure / `AttachCurrentThread`，彻底消除 `gobind-cb` 线程与 `TCCL = null` 污染。Go 侧通过无界 FIFO 事件队列与合并唤醒标志驱动 `eventfd2(0, EFD_NONBLOCK | EFD_CLOEXEC)`，并将 `F_DUPFD_CLOEXEC` 副本 FD 移交 Kotlin。Kotlin 侧无条件通过 `ParcelFileDescriptor.adoptFd` 挂接到进程共享的 `QueuedWork.queue`（`MessageQueue.addOnFileDescriptorEventListener` / 原生 `ALooper` `epoll`），**零新增常驻线程**且无宿主回退分支；每轮 Looper 回调非阻塞最多连续 drain 4 批（256 KiB）即让出，队列抽空时必须在 Go 侧持有 `qMu` 期间清零 `eventfd` 计数以杜绝水平触发 TOCTOU 漏唤醒。
- **64 KiB 共享事件缓冲、有界帧池与 `//gobind:owned` 双向零拷贝**：`GoEventLoop` 独占 1 块 64 KiB 原生 `DirectByteBuffer` 与 1 块 1 KiB `ackPins` 缓冲（最多 128 个待释放 `pinId`，每次 `drain` 顺手批量带回释放）。事件采用 56 B 原生字节序 8 B 对齐头：`<= 4080 B` 小载荷内联写入共享缓冲（8 B 对齐补齐），`> 4080 B` 或 `//gobind:owned return` 经 Go `runtime.Pinner` 零拷贝钉住直传指针。同步 Kotlin -> Go 调用继续沿用 `GoCallFrame` 8 槽有界无锁池（每槽 4 KiB = 16 B 帧头 + 4080 B 内联区，常驻 native 内存封顶 32 KiB；同步 `//gobind:owned return` 在帧头前 24 B 写回 `(len, addr, pinID)`），Go 侧用 `sync.Pool` 复用 `*[4096]byte` `noscan` 缓冲，异步调用在挂起前 100% 归还入参帧。`//gobind:owned` 映射为引用计数的 `OwnedNativeBuffer : AutoCloseable`：入参通过 `borrowAddressAndRetain()` 保活至 Go 结束（调用方在途提前 `close()` 也不触发 UAF），返回值为只读零拷贝视图；同一函数同时含 `//gobind:owned` 入参与返回时，Go `PinOwnedReturn` 做 $O(1)$ 地址区间重叠检查，重叠则先 `bytes.Clone` 再 `Pin` 消除别名 UAF。
- **跨语言句柄与原生缓冲兜底回收**：Go 持有的 Kotlin 代理挂接 `runtime.AddCleanup` 和 `runtime.KeepAlive`；Kotlin 侧的 `Handle`、`GoProxy` 与 `OwnedNativeBuffer` 统一通过 `framework/foundation/kotlin/core` 的 `SystemCleaner.cleaner` 释放 Go 句柄 / `pinId` / `Native.malloc` 内存（API 33+ 直接委托系统 `SystemCleaner`，API 29–32 用 `ReferenceQueue` + `GcSentinel` 唤醒 `Dispatchers.IO`，不养常驻阻塞线程）。

| 双向协程安全不变量 | 保障语义 |
|---|---|
| 双向无条件入场 | `awaitGoCall` / `awaitGoCallOwned` 以及 Go 回调 Kotlin `suspend` 时，即使协程入场前已被取消也不直接短路；Kotlin 统一用 `CoroutineStart.ATOMIC` 派发到 `Dispatchers.IO`，保证预取消场景也能完整入场把 FD 接管并关闭，杜绝 FD 泄漏 |
| 登记顺序与线程隔离 | 先登记在途调用再入场，返回后再挂取消钩子；`QueuedWork` 回调内仅做非阻塞 `gobind_drain_events`、内存解码与派发，严禁执行用户回调或阻塞 I/O，所有同步/异步 Kotlin 回调与 `Unconfined` 续体恢复均派发至 `Dispatchers.IO`（携带正常 `AppClassLoader` TCCL）。只有 `context.Canceled` 映射为 `CancellationException`，超时错误继续保留为 `GoException` |
| 取消竞态保留成功值与防泄漏 | 回调先入表再在 `Dispatchers.IO` 启动，结束时在 `finally` 移除；Go 发出取消后继续等 Kotlin 跑完 `finally` 回包，成功结果优先于取消返回，防止竞态泄漏 FD 或 `SpawnedExecutor`。Kotlin 侧对异步返回的 `Handle`、`GoProxy` 与 `OwnedNativeBuffer` 挂接 `onCancelValue = { it.close() }`，取消竞态下立刻释放泄露句柄或 Go `pinId` |
| 全路径 panic 兜底与原子提交 | 所有 Go `//export` 入口都会捕获 panic 转为 `GoException`（经 `BinderRpc` 映射为 `IllegalStateException`）。多接口参数在最后一步才登记回调句柄，任一前置步骤失败或 panic 立刻回滚；多 `OwnedNativeBuffer` 入参按逆序 `releaseBorrow()` 回滚；返回 `(nil, nil)` 统一报错，空切片/空地址短路返回静态空 `ByteArray(0)` / `OwnedNativeBuffer.empty()` |

Android 侧业务的 Go 日志通过 `framework/foundation/go/logcat`（`Sentry`、`dockerd`、`GoLog`）直接写进 logcat，不绕道 Kotlin 回调。

### 入口与 Employee 方法契约

#### `sentry.Boot` 与 `Sentry`

`sentry.Boot`（`runtime/sentry/go/pkg/sentry`）一次性传入启动所需的全部参数：`ctx`、`containerID`、`dataDir`、OCI `specJSON`、编码后的 `Rootfs` bytes、`hostFontImagesJSON`、可选 `caCertsPEM` 以及 `SentryHostProxy`（封装了 `EmployeeHost` 与进程内 `USBHost`；Supervisor 重启认养后经 `SwapHost` 替换）。

| 方法分组 | 调用模式与代表方法 | 载荷与语义契约 |
|---|---|---|
| 状态与容器生命周期 | `State`（同步）；`Start`、`Restore`、`Checkpoint`、`Pause`、`Resume`、`Stop`、`WaitDone`、`TrimIdleExecutors` 与子容器 `Create`/`Start`/`Wait`/`DestroySubcontainer`（`suspend`） | `State` 在同一把锁内按值返回 `//gobind:record` `StateSnapshot`；子容器接收独立的 `specJSON`、`Rootfs` bytes 与 stdio FD |
| 进程、cgroup 与文件 | `Exec`、`Processes`、`Stats`、`MemoryUsage`、`Read`/`WriteCgroupControl`、`UpdatePidsLimit`、`StatPath`、`ReadPath`、`ArchivePath`、`ExtractToDir`（`suspend`）；`Signal`、`SignalForeground`（同步） | 复合结构走 `bindings.proto` 字节透传；文件操作移交管道 FD 与 `ExtractOptions` bytes，`ReadPath` 有界直读普通文件（≤ 512 KiB）并返回结构化 `FileContent` |
| 流式诊断与 trace | `ReadFile`、`DumpStacks`、`Profile`、`MetricMetadata`、`ExportMetrics`、`TraceMetadata`、`StreamTrace` 与 `Create`/`List`/`DeleteTrace`（同步） | 流式方法返回 `//gobind:record` `StreamDescriptors`，由 Kotlin 构造 [`SharedReadableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) |
| 网络、USB、CA 与能力 | `Connect`、`Redirect`、`Unredirect`、`Add`/`RemoveNetworkInterface`、`Add`/`RemoveRoute`、`UpdateCACerts`（`suspend`）；`SwapHost`、`SetNetworkBinding`、`ExecutorUsage`、`CPUFeatures`、`SyscallCompatibility`、`SetLogLevel`、`USBDeviceAttached`、`USBDeviceDetached`（同步） | 网卡传入三枚 `netring` FD（出错时由 Go 全部关闭）；USB 热插拔传纯值 `USBDeviceSnapshot`；CA 热更新接收 PEM 字节 |

#### `engine.Start`

`engine.Start`（`runtime/engine/go`）在 `engine` 进程中启动 `dockerd`（见[容器引擎](../engine/overview.md)），传入 `ctx`、`root`、`dataDir`、`apiSocket`、平台列表（`linux/arm64,linux/amd64,linux/386`）、启动期 `caCertsPEM` 以及 `EngineContainerHost`。返回的 `*engine.Daemon` 暴露 `suspend` 方法 `Stop`、`ReadConfig`、`UpdateConfig`、`ProbeRegistry`，以及同步方法 `ContainerExited`、`SetContainerNetworkBinding`、`SocketPath`。`engine.Host` 回调中除 `Signal`、`SignalForeground`、`DestroyContainer` 外都是 `suspend`，Kotlin 侧用 `CoroutineStart.ATOMIC` 无条件入场并在挂起前接管 FD；Go 与 Go 之间的 Protobuf 消息经 `SentryControl` 透传，零解包开销。

---

## Kotlin ↔ Rust（`UniFFI 0.33` 与 `AIDL NDK Binder`）

全仓 **10 个**宿主原生 Rust 库都由 Bazel 调用 `uniffi-bindgen`（`0.33.0`）在输出树生成私有 Kotlin 绑定。Android NDK 系统库的 JNA 绑定统一收口在 `framework/foundation/kotlin/core` 的 `com.github.asl.foundation.os`（`LibBinderNdk` 封装 `libbinder_ndk.so`，`LibAndroid` 封装 `libandroid.so`）。

| 分类 | 原生库与所属域 | 核心对象与线程模型 |
|---|---|---|
| 同步 · 无 Tokio（3） | `libasl.foundation.jni.so`（`framework/foundation/rust/jni`） | `NativeSharedReader`、`NativeSharedWriter`、`NativeUnixSocket`、`NativeErofsArchive`，以及基于 Rust `zip` + `goblin` 的 `Elf64Inspector` / `ZipArchiveInspector`；懒加载、零拷贝 `&mut [u8]` |
| 同步 · 无 Tokio（3） | `libasl.executor.so`（`runtime/executor/rust`） | `createExecutorBinder` 返回带 `+1` 引用计数的 `AIBinder*`，经 `LibBinderNdk` 转为 `IBinder` 后交给 Sentry Go 的 `BpExecutor` 独占接管 |
| 同步 · 无 Tokio（3） | `libasl.graphics.client.so`（`runtime/graphics/rust/client`） | `DisplayInputClient`；由独立 `ALooper` 线程处理原生触控、按键和 `GameTextInput`，再经 `SOCK_SEQPACKET` 直投 `InputHub` |
| 同步 · 内置 Tokio（2） | `libasl.tpm.so`（`runtime/tpm/rust`） | `NativeTpmSession` + 同步回调 `TpmStateStore`；单容器独占进程内置单线程 Tokio 承载 `dev.asl.Tpm1` |
| 同步 · 内置 Tokio（2） | `libasl.inference.so`（`runtime/inference/rust`） | `NativeInferenceServer`；内置 2 线程 Tokio 承载每容器 KServe v2 gRPC 与 `dev.asl.Inference1` / `Shm1` |
| 异步 Tokio 导出（5） | `libasl.audio.so`（`runtime/audio/rust`） | `AudioServer` + `AudioCallbacks`；用 `spawn_blocking` 进入 PulseAudio 主循环，音频焦点与授权走无锁原子更新 |
| 异步 Tokio 导出（5） | `libasl.bluetooth.so`（`runtime/bluetooth/rust`） | `NativeBluetoothSession` + `BluetoothHost`；Tokio 承载 `dev.asl.Bluetooth1`，BlueZ 5.88 对象统一收口在唯一 `asl-bt-reactor` 线程 |
| 异步 Tokio 导出（5） | `libasl.graphics.so`（`runtime/graphics/rust/server`） | `NativeGraphicsSession`；窗口附着投递到 `asl-vsync` 线程，`KmsServer` 和 `AgentBridge` 事件经 `mpsc` `suspend` 回传 |
| 异步 Tokio 导出（5） | `libasl.codec.so`（`runtime/codec/rust`） | `NativeCodecSession`；解码通过 `&mut [u8]` 零拷贝直填 `MediaCodec` `DirectByteBuffer`，编码为每个实例维护独立的 NDK `AMediaCodec` GL 线程 |
| 异步 Tokio 导出（5） | `libasl.camera.so`（`runtime/camera/rust`） | `NativeCameraSession` + `CameraHost`；Tokio 承载 `dev.asl.Camera1`，CPU 路径零拷贝写 `memfd`，硬件路径维护独立 GL 线程 |

除 `libasl.foundation.jni.so` 外，其余业务 Rust 库在加载时都会直接初始化 Android logcat 日志后端。UniFFI 错误通过 `#[derive(uniffi::Error)]` 映射成强类型 Kotlin 异常，NDK Binder 则通过 `ndk::ScopedAStatus` 返回明确状态。

---

## P2P D-Bus 控制面契约（`contracts/dbus/`）

非实时的跨进程扩展控制面统一采用无 `dbus-daemon` 守护进程的点对点（P2P）D-Bus，底层基于 `AF_UNIX SOCK_STREAM`、SASL `EXTERNAL`/`ANONYMOUS` 鉴权和原生 `SCM_RIGHTS` FD 传递。全部接口以 `contracts/dbus/` 为唯一定义源（基于 Rust `zbus 6.7.0` 的 `#[zbus::interface]`，共 **7 模块 / 8 接口**）：

- **Rust 端**：共用 `framework/dbus`（`P2pDbusServer`、`AuthMode` 以及 `Errno <-> dev.asl.Error.{NAME}` 双向错误映射），客户端直接用 `zbus` 宏生成代理。
- **Go 端（Sentry）**：构建期先由 `//contracts/dbus:dbus_introspect` 导出 freedesktop Introspection XML，再经 `//bazel/rules:dbus_go.bzl` + `dbus-codegen-go` 生成强类型 `godbus/dbus/v5` 客户端。运行期由 `extensions/internal/hostdev` 统一管理鉴权、单例服务断线自愈与 `FD_CLOEXEC`。

| 接口与对象路径 | 消费双端 | 职责边界 |
|---|---|---|
| `dev.asl.Bluetooth1`（`/dev/asl/Bluetooth`） | Sentry `bluetooth` <-> `BluetoothService` | 控制器与流建链控制面；实际 MGMT/ATT/RFCOMM/L2CAP 数据走 `SCM_RIGHTS` 传递的 `SOCK_SEQPACKET` FD |
| `dev.asl.GraphicsAgent1`（`/dev/asl/GraphicsAgent`） | 客体 `asl-guest-agent` <-> `GraphicsService` | 输入法（IME）、光标遮挡、双向剪贴板、输出管理、软键盘与防休眠 |
| `dev.asl.Tpm1`（`/dev/asl/Tpm`） | Sentry `vtpm` <-> `TpmService` | TPM 2.0 原始帧透传与热快照/恢复字节数组 |
| `dev.asl.Camera1`（`/dev/asl/Camera`） | Sentry `v4l2` <-> `CameraService` | 虚拟摄像头列表、流启停、帧就绪通知与 AHB 池注册 |
| `dev.asl.Codec1`（`/dev/asl/Codec`） | Sentry `v4l2` <-> `CodecService` | `/dev/video32` 解码与 `/dev/video33` 编码控制及 AHB 池化交付 |
| `dev.asl.Inference1`（`/dev/asl/Inference`） | Sentry `boot/inference` <-> `InferenceService` | 容器启动握手（`Attach()`），登记每个容器的 D-Bus 桥 |
| `dev.asl.Shm1` / `dev.asl.ShmSink1`（`/dev/asl/Shm{,Sink}`） | 宿主 Employee（`InferenceService`）<-> Sentry `ShmExporter` | 通用 `/dev/shm/{key}` 查表请求与宿主 `memfd` 同步回送（详见[加速推理](../inference/overview.md)） |

60/120 Hz 的实时显示和渲染数据面（`KmsServer`、`InputHub`、`Kumquat` 3D 环、`AhbPool` 侧通道）为了满足逐帧延迟要求，改用二进制 `SOCK_SEQPACKET`（`contracts/abi/rust/{kms,input}`）。

---

## Protobuf 与二进制 ABI 契约

跨语言运行期 Protobuf schema 统一维护在 `contracts/proto/`（共 **9 份** `.proto` 文件，外加 `@gvisor_sandbox_options` 只读描述符）；跨组件二进制/线协议 ABI 统一维护在 `contracts/aidl/executor/` 与 `contracts/abi/{go/{hosted,netring},rust/{input,kms,shim}}/`（共 **6 套**）。它们全部由 Bazel 在输出树单源生成，工具链版本由[第三方依赖](../../development/third-party.md)统一锁定。

```mermaid
flowchart TB
    Proto["contracts/proto/（唯一 Protobuf 契约源）"]
    Proto --> BazelGo["Go：protoc + protoc-gen-go"]
    Proto --> BazelJvm["JVM：protoc + grpc-java/kotlin"]
    Proto --> BazelTs["TypeScript：ts_proto_library"]
    Proto --> BazelPy["Python：protoc + pyi + grpclib"]
    Proto --> Prost["Rust：prost-build · tonic + 唯一 protoc"]
    BazelGo --> Core["hosted_go · gobind_ir_go"]
    BazelJvm --> Android["hosted · devtools · dashboard · grpcjsb · gobind_ir_java"]
    BazelTs --> Web["grpcjsb_ts · dashboard_ts · dashboard_display_ts"]
    BazelPy --> DevTools["devtools/python/cli（Cosmo Python Fat APE）"]
    Prost --> Rust["foundation/rust/jni · runtime/executor/rust · runtime/inference/rust"]
```

- **二进制 ABI 单向同步工具**：`tools/hosted-abi` 从 `contracts/abi/go/hosted` 生成 Rust 常量与偏移核对；`tools/abi-codegen` 从 `contracts/abi/rust/{shim,kms,input}` 生成 Go 常量与结构体；`tools/uniffi-bindgen` 与 `tools/gobind/{go,kotlin}` 分别驱动 Rust 与 Go 的 Kotlin 绑定生成。

| Schema 路径 | 消费语言与 Bazel 目标 | 职责 |
|---|---|---|
| `contracts/proto/asl/devtools/edge.proto` | Python / JVM（`:devtools_jvm`） | `DevToolsEdge` 双向流与 `runsc`/`display` 命令帧（见[启动握手与流协议](../devtools/protocol.md)） |
| `contracts/proto/asl/hosted/bindings.proto` | Go / JVM / Python（`:hosted_go`, `:hosted_jvm`） | `ExecRequest`、`ProcessList`、`MemoryUsage`、`ContainerStats`、`NetworkInterface`、`Route`、`ExecutorUsageSnapshot` 等共享结构 |
| `contracts/proto/asl/hosted/stream.proto` | Go / Rust（`:hosted_go`, `foundation/rust/jni`） | [`SharedReadableChannel` / `SharedWritableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) 控制帧 |
| `contracts/proto/asl/hosted/trace.proto` | Go / JVM / Python（`:hosted_go`, `:hosted_jvm`） | gVisor seccheck 事件会话配置 |
| `contracts/proto/asl/hosted/executor.proto` | Go / JVM / Rust（`:hosted_go`, `:hosted_jvm`, `executor`） | [Executor 引导、就绪与映射批次协议](executor-channel.md#引导消息与就绪握手) |
| `contracts/proto/asl/dashboard/{dashboard,display}.proto` | JVM / TypeScript（`:dashboard_*`） | 仪表盘状态查询、引擎配置/探测、视口控制与显示状态服务（`DisplayBridgeService`） |
| `contracts/proto/gobind/ir.proto` | Go / JVM（`:gobind_ir_go`, `:gobind_ir_java`） | 双 Action `gobind` 中间表示契约，独立于 `asl/**` |
| `contracts/proto/grpcjsb/frame.proto` | JVM / TypeScript（`:grpcjsb_jvm`, `:grpcjsb_ts`） | 通用 WebView gRPC 二进制多路复用帧协议（`ClientFrame` / `ServerFrame`） |
| `sandboxexec/proto/sandbox_options.proto`（`@gvisor_sandbox_options`） | Python（`devtools/python/cli`） | `devtools runsc sandboxexec --options` 解析 |
