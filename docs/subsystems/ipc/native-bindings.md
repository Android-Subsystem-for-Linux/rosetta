# 原生绑定边界与 Protobuf 契约

[文档目录](../../README.md) · [Binder 协议](binder.md) · [Executor 通道](executor-channel.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/gobind/` · `tools/gobind/` · `contracts/proto/` · `contracts/dbus/` · `contracts/abi/`

**ASL 在 Android 进程内按职责使用三套跨语言原生边界：`gobind`（Protobuf IR + JNA Direct Mapping + KotlinPoet 2.5.0，共享 `//framework/gobind/kotlin` 纯 Kotlin 运行时，承载 Kotlin ↔ Go）、`UniFFI 0.33`（Kotlin ↔ Rust，按库选择同步或 Tokio 异步）与 `AIDL NDK Binder`（Sentry Go ↔ Executor Rust 直连），跨语言复合消息由 `contracts/proto/` 单源生成，二进制线协议由 `contracts/abi/` 与 `contracts/aidl/` 单源维护。**

共同边界原则：
- 普通标量与固定小对象直接传强类型（纯值 Go 结构体标注 `//gobind:record` 生成纯 Kotlin `data class` 按线性字节缓冲一次值传递）；
- 跨 Go / Kotlin / Rust / Python 共享的集合与结构使用 `contracts/proto/asl/` 同源 Protobuf 编码字节，不手写镜像 DTO；
- 阻塞、I/O 与可取消长等待一律异步化为 Kotlin `suspend` 协程（Go 侧直接写原生 `ctx context.Context`），不在调用或 Binder 线程内阻塞；
- OCI `config.json`、`daemon.json` 与 Room 参数快照继续保留 JSON。

| 边界方案 | 服务角色 / 场景 | 异步与取消模型 | FD 与载荷策略 |
|---|---|---|---|
| `gobind`（JNA + KotlinPoet）与 `//framework/gobind/{go,kotlin}` | `EngineRole`（`libasl.engine.so`）、`SentryRole`（`libasl.sentry.so`）及任意外挂 Go 角色（Kotlin ↔ Go） | 全 APK 唯一 `//framework/gobind/kotlin` Kotlin 运行时与 `//framework/gobind/go` Go 运行时（`GobindModule` 懒加载 `GoRuntime.load`，GC 句柄回收委托 `//framework/foundation/kotlin` `SystemCleaner.cleaner`，异步回调默认运行于 `Dispatchers.IO`）；Go 原生 `ctx context.Context` 自动映射双向 `suspend`，取消双端穿透 | 标量/句柄直走寄存器；`//gobind:record` 按宿主原生字节序经 8 槽 4 KB 有界无锁池 `GoCallFrame` 原地编解码（≤ 4080 B 零 `C.malloc` / 零二次 `gobind_free`）；`[]byte` 入口同步拷贝进 Go 堆，空切片严格映为 `ByteArray(0)`；同步热路径支持 `//gobind:direct` `DirectByteBuffer` 零拷贝；集合走 `contracts/proto/` `[]byte`；FD 经 `int64` + `adoptFd`/`detachFd` 显式移交 |
| `UniFFI 0.33`（同步 / Tokio 异步） | `foundation/rust/jni`、`ExecutorRole`、`display/rust/client`、`TpmRole`（同步，零 Tokio）；`AudioRole`、`BluetoothRole`、`CameraRole`、`CodecRole`、`DisplayRole`（Tokio 异步） | 同步零拷贝直调或 `#[uniffi::export(async_runtime = "tokio")]` 暴露 `suspend` 与 `mpsc` 事件流 | 强类型 record/enum 与 `&[u8]`/`&mut [u8]` 零拷贝；`ExecutorRole` 经 `createExecutorBinder` 取 `+1` `AIBinder*`，再经 `//framework/foundation/kotlin` 的 `com.github.asl.foundation.os.LibBinderNdk` 转为 `IBinder` |
| `AIDL NDK Binder` | Sentry Go → Executor Rust（`IExecutor`） | 同步 NDK 事务承载 `attach` / `createThread` / `filesUpdated`，`oneway` 承载 `setProcessName` / `setProcessPriority`，不经 Kotlin/JVM | 单源 `IExecutor.aidl` / `ExecutorAttachResult.aidl` 生成 C++ `Bp`/`Bn` 绑定；`ExecutorBootstrap` / `ExecutorReady` / `FilesUpdate` 走 PB bytes，入参 FD 经 `BorrowedScopedFd`/`BorrowedScopedFdVector` + `dup_borrowed` 交接，`attach` 返回的 `/proc/self/{fd,limits}` FD 由 `ScopedFileDescriptor` 移交后自动关闭本地副本 |

```mermaid
flowchart TB
    Call["Kotlin / Go / Rust 跨语言边界"] --> Go["Kotlin ↔ Go<br/>gobind（JNA + KotlinPoet）<br/>libasl.engine.so · libasl.sentry.so"]
    Call --> RustSync["Kotlin ↔ Rust（同步 UniFFI 0.33）<br/>foundation.jni · core.shim · display.client · tpm"]
    Call --> RustAsync["Kotlin ↔ Rust（Tokio 异步 UniFFI 0.33）<br/>audio · bluetooth · camera · codec · display"]
    Call --> NdkB["Go ↔ Rust 直连（AIDL NDK Binder）<br/>BpExecutor ↔ BnExecutor（IExecutor）"]
    Proto["contracts/proto/asl/"] --> Go & RustSync & RustAsync
    Abi["contracts/aidl/executor · contracts/abi/{go,rust}/*/"] --> Go & RustSync & RustAsync & NdkB
```

---

## Kotlin ↔ Go（`gobind` + JNA）

Go ↔ Kotlin 绑定采用与 Rust `UniFFI 0.33` 同构的双 Action 代码生成管线（`tools/gobind/{go,kotlin}` + `//bazel/rules:gobind.bzl`），直接复用全仓统一锁定的 **JNA `5.19.1`** 传输层（零 `<jni.h>`，零中间 Java 代码）：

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
    GoC --> So["go_binary(c-shared) + android_elf_audit<br/>libasl.engine.so · libasl.sentry.so"]
    KtSrc --> KtLib["kt_android_library（strict_kotlinc_options）<br/>:engine_gobind · :sentry_gobind"]
    Rt["//framework/gobind/kotlin（手写 Kotlin）<br/>GoRuntime · GoCallFrame · GoBuffer · SystemCleaner.cleaner"] --> KtLib
```

### 双 Action 管线与显式导出指令

- **Action 1（`//tools/gobind/go`，Go）**：解析 `rules_go` `.x` 导出归档与 `arc.data.srcs` AST 注释，执行逆变/协变接口方向不动点分析，输出确定性 Protobuf `ir.pb` 与固定 2 文件纯 C ABI Go 桥（`gobind_main.go` 的 7 个 1 行 `//export` 转发桩与 `gobind_bridge.go`），静态运行时由手写 `//framework/gobind/go` 包提供（经 `runtime_go_dep` 显式注入）。只修改 Go 函数体而不改变导出签名时，`ir.pb` 字节完全不变，Action 2 与下游 Kotlin 编译全量命中缓存。
- **Action 2（`//tools/gobind/kotlin`，JVM + KotlinPoet 2.5.0）**：读取 `ir.pb` 生成 100% 纯 Kotlin `.srcjar`（直接通过 `strict_kotlinc_options` `-Wextra -Werror` 编译）与 `consumer.pro`：UniFFI 风格顶层函数、包级 JNA Direct Mapping `GobindNative`（裸 `Long` 原生地址零 `Pointer` 包装）、模块级 `GobindModule` 5-callback 分派器、POD `data class`（含精确 `encodedSize()`）、`Handle : AutoCloseable` 与原生 `interface`。

| 导出指令 | 作用对象与约束 | 生成的 Kotlin 表面 |
|---|---|---|
| `//gobind:export` | 顶层函数、`interface` | Kotlin 顶层函数（带 `ctx context.Context` 则为 `suspend fun`）；Kotlin `interface`（按方向分析决定 Go 代理或 Kotlin 回调分派） |
| `//gobind:object` | 有状态 `struct`（须 `*T` 传/返） | `class Foo : AutoCloseable`（`AtomicLong` 单调句柄、`Reference.reachabilityFence` 防并发回收、`close()` 同步释放） |
| `//gobind:record` | 纯值 `struct`（须值 `T` 传/返） | 纯 Kotlin `data class`（含 `encodedSize()`，经原生字节序 `GoCallFrame` 一次按值传递，含 `ByteArray` 字段自动生成 `equals`/`hashCode`） |
| `//gobind:direct <param>` | 仅同步顶层函数或 `object` 方法的 `[]byte` 入参（禁用于异步 `ctx`、返回值、`record` 与 `interface`） | 映射为 `java.nio.ByteBuffer`；校验 `isDirect && !isReadOnly` 后经 `GoCallFrame.directBufferAddr` 传裸 `Long` 地址 → Go `unsafe.Slice` 零拷贝传递（`remaining() == 0` 传 `0L` 安全放行 `allocateDirect(0)`） |

### 共享运行时、多 Go 角色拆分与 `SystemCleaner.cleaner`

受 Go `c-shared` 单进程单运行时约束，结合 Employee 单进程终生承载单一角色的架构，全仓通过 `//framework/gobind/kotlin`（Kotlin）、`//framework/gobind/go`（Go）与 `//bazel/rules:gobind.bzl` 支持任意数量的独立 Go 角色 `.so`：

- **全 APK 唯一共享双端运行时（`//framework/gobind/kotlin` + `//framework/gobind/go`）**：Kotlin 侧作为手写 `kt_android_module` 提供 `GoRuntime`、8 槽有界无锁池 `GoCallFrame`（纯 `Native.malloc(4096)` ↔ `Native.free` 严格配对，16 B 帧头 + 4080 B 内联区，全进程常驻 native 内存封顶 32 KB）、原生字节序 `GoBufferWriter`/`GoBufferReader`（零 `ByteArrayOutputStream`，孤立代理项按 3 字节 `U+FFFD` 编码）与 `GoException`，直接复用全仓统一锁定的 **JNA `5.19.1`**；Go 侧手写 `//framework/gobind/go` 提供 LP64 `_Static_assert`、5 个静态回调原子槽、`sync.Pool` 池化 `*[4096]byte` 帧缓冲（`noscan`）、原生字节序 `Writer`/`Reader` 与句柄/取消/回调表。Go 侧仅导出 7 个共享运行时 C ABI 符号（`gobind_init_callbacks`、`gobind_free`、`gobind_alloc`、`gobind_release_handle`、`gobind_clone_handle`、`gobind_cancel_go_call`、`gobind_complete_kotlin_call`），Kotlin 侧全局只向 JNA 注册 5 个静态 `Callback`（`onGoCallDone`、`onCancelKotlinCall`、`onDropKotlinHandle`、`onInvokeKotlinSync`、`onInvokeKotlinAsync`，统一配置 `CallbackThreadInitializer(daemon = true, detach = false)` 并在外层捕获 `Throwable` 防异常穿透 `libffi`）。
- **单进程单 Go 库守卫与懒加载**：`GoRuntime.load(libName, dispatcher)` 不依赖 Android `Context`，严格维护 `loadedLibrary` 状态机（同库幂等、同进程跨库抛 `IllegalStateException`、未加载拦截）；各角色模块的 `GobindModule` 在首次调用时惰性触发加载，多包模块（如 `sentry` + `proxy`）共享唯一的模块级 `GobindModule` 回调分派器：
  - `//runtime/engine/go` → `libasl.engine.so`（`:engine_gobind`，包 `com.github.asl.sys.engine.gobind`；零 gVisor 内核、`libbinder_ndk` 与 `libc++_shared.so` 依赖）；
  - `//runtime/sentry/go` → `libasl.sentry.so`（`:sentry_gobind`，包 `com.github.asl.sys.sentry.gobind`；零 Moby/BuildKit/Containerd 依赖）。
- **GC 句柄回收与 `//framework/foundation/kotlin` `SystemCleaner.cleaner`**：
  - Go 持有 Kotlin 代理时挂 `runtime.AddCleanup` 释放 `HandleMap` ID，并在每次回调返回后调 `runtime.KeepAlive` 防提前回收；
  - Kotlin `Handle` / `GoProxy` 直接通过 `//framework/foundation/kotlin` `SystemCleaner.cleaner` 兜底释放 Go 句柄（`//tests/gobind/kotlin` 宿主集成测试亦直接消费真实 `//framework/gobind/kotlin` 与 `SystemCleaner.cleaner`）：API 33+ 经 `@RequiresApi(33)` 隔离类委托系统 `android.system.SystemCleaner.cleaner()`（零额外线程）；API 29–32 采用 `ReferenceQueue` + `PhantomReference` + 非内联 `GcSentinel.finalize()` 唤醒 `CoroutineScope(SupervisorJob() + Dispatchers.IO)` 排空队列（零常驻阻塞线程、活跃表空时自动撤防、`yield()` 规避 `FinalizerDaemon`/`ReferenceQueueDaemon` 竞态，并由 `framework/foundation/kotlin/consumer-rules.pro` 保留 `GcSentinel.finalize()`，经 `//framework/foundation/kotlin:system_cleaner_test` 回归守护）。

### 传输分配策略与双向协程不变量

| 数据通道 | 传输与分配策略 |
|---|---|
| Kotlin → Go 同步调用（标量 / `//gobind:direct` / 变长载荷） | C 返回值寄存器直返 `status`，标量/句柄读写 `GoCallFrame` 16 B 帧头（**0 JVM 堆分配**）；`//gobind:direct` 传裸 `Long` 地址零拷贝直达 Go `unsafe.Slice`；含 `string`/`[]byte`/`Record` 入参按精确 `encodedSize()` 原地写入 `GoCallFrame` 4080 B 内联区（> 4080 B 走确定性 `Native.malloc`/`Native.free`）；Go 侧返回 ≤ 4080 B 载荷由 `gobindrt.NewFrameWriter` 直接写入 `frame+16`（**0 Go 堆分配、0 `C.malloc`、0 二次 `gobind_free`**），仅 > 4080 B 溢出走 `C.malloc` + `finally { gobind_free }` |
| Kotlin → Go 异步调用（`ctx`） | 入口直接返回 `void*`（`0L` 表示成功，极罕见同步校验错误返回长度前缀错误块保 `\u0000`，**零 `LongArray(3)`**）；wire 入参借帧严控在 `start` 同步闭包内，挂起前 100% 归还池槽；完成回调 `onGoCallDone` 经 `scalar: Long` 寄存器直返标量/句柄，`String`/`[]byte` 零拷贝直传裸指针，`Record` 经 `sync.Pool` 池化缓冲编码并由 Kotlin `wrapNativeBuffer` 原地解码 |
| Go → Kotlin 同步/异步回调 | 0 参/单标量参直走 `arg0: Long` 寄存器，单 `string`/`[]byte` 直传 `unsafe.StringData`/`unsafe.SliceData` 裸指针，多参/Record 借用 Go `sync.Pool` `*[4096]byte` 帧；同步回调输出借用 `sync.Pool` 帧（≤ 4080 B Kotlin 原地写回，**0 反向 `gobind_alloc`**，> 4080 B 走 `gobind_alloc` + Go `C.free`）；异步完成 `gobind_complete_kotlin_call` 标量/句柄直走 `scalar` 寄存器 |

双向 `context.Context` ↔ `suspend` 协程与传输层遵守七条安全不变量（由 `//tests/gobind/kotlin:gobind_jna_integration_test` 15 项真实 JVM ↔ Go `.so`/`.dylib` 宿主集成测试、`//framework/gobind/kotlin:{go_buffer_test,go_runtime_test}` 与 `//framework/gobind/go:gobindrt_test` 回归守护）：

1. **双向无条件入场（FD 零泄漏）**：Kotlin → Go `awaitGoCall` 与 Go → Kotlin `suspend` 回调均不在入场前因预取消短路；Go 业务侧（`task.go`/`exec.go`/`containerfs.go`）在调用前显式检查 `ctx.Err()`，一旦调用即保证 Kotlin 以 `CoroutineStart.UNDISPATCHED` 执行同步前段（完成 `ParcelFileDescriptor.adoptFd` 与 `try/finally` 关闭 FD）。
2. **Kotlin → Go 同步登记、线程隔离与超时区分**：先登记 `inFlightGoCalls[callId]` → 调 Go 同步入场 → 返回后再挂 `invokeOnCancellation` 取消 Go `ctx`；返回 `Handle`/`Interface` 使用 3 参 `cont.resume(v) { _, leaked, _ -> leaked.close() }` 兜底释放；`onGoCallDone` 先在回调栈帧内同步完成解码，若调用方为 `Dispatchers.Unconfined` 或无拦截器则切至 `Dispatchers.IO` 恢复（绝不在 Go cgo 线程同步跑业务协程）；仅 `context.Canceled` 映射为 `CancellationException`，内部 `context.DeadlineExceeded` 保持为 `GoException`。
3. **Go → Kotlin 槽位先入表与跳板防死锁**：`CallbackSlot` 先入 `inFlightKotlinCalls[cbId]` 再于 `Dispatchers.IO` 作用域以 `CoroutineStart.UNDISPATCHED` 启动并 `attachJob`，`finally` 移除；若启动协程前异常则同步返回非 0 状态，Go 立刻清理 `cbTable[cbId]` 避免死锁。
4. **Go → Kotlin 取消竞态保留成功值**：`<-ctx.Done()` 发送 `onCancelKotlinCall` 后必须继续等待 Kotlin `finally` 完成并回调；若 `res.Status == StatusOK` 则优先返回成功值，防止取消竞态泄漏 FD 或 `SpawnedExecutor`。
5. **全路径 `recover()` 与无 `error` 同步回调 fail-fast**：全部同步与异步 Go `//export` 入口统一直接 `defer` `gobindrt.RecoverFrame` / `RecoverAsyncStart`，Go panic 转为 `GoException`（再经 `BinderRpc` 转为 Binder 可序列化的 `IllegalStateException`）；无 `error` 返回值的同步 Kotlin 回调抛异常或解码失败时，Go 侧显式 `panic` 传播而不静默返回零值。
6. **多接口参数原子提交零泄漏**：Kotlin 侧最后一步才 `insertKotlinHandle`，Go 入口先完成 receiver/handle/wire 全部校验并挂 `_ifaceCommitted` 回滚 `defer`，任意前置失败或 panic 均即时释放已分配的 Kotlin 接口句柄。
7. **空句柄、CheckJNI 防护与热路径边界**：Go 返回 `(nil, nil)` 句柄或接口统一报 `GoException`；`wrapNativeBuffer` 首行短路 `0L`/`0` 返回静态空 `ByteBuffer` 防止 Android Debug CheckJNI 崩溃；瞬时状态查询、信号与非阻塞 `SharedReadableChannel` 建链保持同步；`CreateThread` 等 `IExecutor` 控制调用由 Sentry Go 经 NDK `libbinder_ndk.so` 直连 Executor Rust，不经 Kotlin。`AssetFiles.OpenAssetFD` 通过原生 `ctx` 回调在 `SentryRole` 同进程 `Dispatchers.IO` 协程内经 `ProxyAssetFds.Pool` 完成打开/复用而不占住 Sentry Go 线程。

### 入口与角色方法契约

#### `sentry.Boot` 与 `Sentry`

`sentry.Boot`（位于 `runtime/sentry/go/pkg/roles/sentry`，Kotlin 顶层 `suspend fun boot(...)`）一次传入 `ctx`、`containerID`、`dataDir`（decorfs 在其下定位 `decorfs/`）、原始 OCI `specJSON`、编码后的 `Rootfs` bytes、`hostFontImagesJSON`（宿主字体 EROFS 清单）、`caCertsPEM`（可选初始宿主机 CA 证书 PEM 字节，空切片表示未预加载）与 `SentryHostProxy`（直接实现生成的 Kotlin 接口，包装本 Employee 的 `EmployeeHost`：`SpawnExecutor`、`EnsureSingleton` 与 `OpenAssetFD` 为 `suspend fun`，`ContainerExited` 同步；`SpawnedExecutor` 的 `ID`/`TakeBinder` 同步、`Detach`/`Abort` 为 `suspend`；Boss 重启认养后经 `SwapHost` 换新 host）。OCI root/bind 在 Sentry 内部直接转为 decorfs `MountOptions` 与 `PreparedMount`，不经跨语言挂载 FD 批次，见 [decorfs](../decorfs/overview.md)。

| 方法分组 | 典型方法与调用模式 | 参数与返回契约 |
|---|---|---|
| 状态快照 | `State`（同步） | 同一锁内按值返回 `//gobind:record` `StateSnapshot`（`status`、`exitCode`），零跨边界字段 getter，Kotlin 直接构造 `SentryState` |
| 容器与子容器生命周期 | `Start` / `Restore` / `Checkpoint` / `Pause` / `Resume` / `Stop` / `WaitDone` / `TrimIdleExecutors`；`CreateSubcontainer` / `StartSubcontainer` / `WaitSubcontainer` / `DestroySubcontainer`（均 `suspend`） | 根容器启停与快照恢复、空闲池回收；子容器传 `containerID`、`specJSON`、`Rootfs` bytes、可选 `pidTargetID`/`ipcTargetID` 与 stdio FD；`WaitSubcontainer` 返回退出码 |
| 进程与 exec | `Exec`、`Processes`、`Stats`、`MemoryUsage`（`suspend`）；`ExecSession.WaitExit`（`suspend`）、`Signal` / `SignalForeground`（同步） | 使用 `contracts/proto/asl/hosted/bindings.proto` 编码字节（`ExecRequest`、`ProcessList`、`ContainerStats`、`MemoryUsage`）；`Processes` 复用 gVisor `control.Processes` 不暂停 guest |
| cgroup 与文件 | `ReadCgroupControl` / `WriteCgroupControl` / `UpdatePidsLimit`；`StatPath` / `ArchivePath` / `ExtractToDir`（均 `suspend`） | cgroup 传字符串与 `int64`（见[cgroup 控制](../kernel/capabilities.md#cgroup-控制)）；文件操作传容器路径、管道 FD（Kotlin `detachFd` 移交 Go）与 `ExtractOptions` bytes，返回 `PathStat` / `FileOpResult` bytes |
| 流式导出与跟踪 | `ReadFile` / `DumpStacks` / `Profile` / `MetricMetadata` / `ExportMetrics` / `TraceMetadata` / `StreamTrace`（同步建链）；`CreateTrace` / `ListTrace` / `DeleteTrace`（同步） | 流式方法按值返回 `//gobind:record` `StreamDescriptors`（`memoryFD`、`controlFD`、`capacity`、`slotBytes`），由 Kotlin `adoptFd` 构造 [`SharedReadableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel)；trace 使用 `trace.proto` 的 `TraceCreateRequest` / `TraceSessionList` |
| 网络与转发 | `Connect` / `Redirect` / `AddNetworkInterface` / `RemoveNetworkInterface` / `AddRoute` / `RemoveRoute`（均 `suspend`） | `Connect` 连上后才交付 Unix socket FD（中途取消立即关闭）；网卡传 `NetworkInterface` bytes 与三枚 `netring` FD（`ringMemFD`/`txEventFD`/`rxEventFD`，出错时 Go 关闭全部三枚 FD），路由传 `Route` bytes，语义见[连接与转发](../kernel/network.md#连接与转发)与[加入的网卡](../kernel/network.md#加入的网卡) |
| 能力与诊断 | `SwapHost`、`Signal`、`SignalForeground`、`ExecutorUsage`、`CPUFeatures`、`SyscallCompatibility`、`SetLogLevel`（同步）；`UpdateCACerts`（`suspend`） | 返回 `ExecutorUsageSnapshot`、`CpuFeatures`、`SyscallCompatibility` 编码字节（`ExecutorPhase` 仅接受 `ACTIVE`/`CLEANING`/`IDLE`/`RETIRING`）；`UpdateCACerts` 接收宿主机 CA PEM 字节，内核就绪时原子刷新 `/mnt/asl/run/ssl/ca-certificates.crt` |

#### `engine.Start`

`engine.Start`（位于 `runtime/engine/go`，Kotlin 顶层 `suspend fun start(...)`）在 engine Employee 进程启动 dockerd，见[容器引擎](../engine/overview.md)：传入 `ctx`、`root`（`<dataDir>/engine`）、`dataDir`、`apiSocket`（抽象 socket 名）、逗号分隔的 `platformList`（如 `linux/arm64,linux/amd64`）、`caCertsPEM`（启动期 `AndroidCaCertStore` CA PEM 快照，空切片时跳过写入）与 `Host`（`EngineContainerHost` 直接实现生成的 Kotlin 接口，把 containerd task 映射到子 Sentry 的 `SentryControl`），返回 `*engine.Daemon`（`Stop`、`ReadConfig`、`UpdateConfig` 与 `ProbeRegistry` 为 `suspend`；`ContainerExited` 与 `SocketPath` 为同步）。

`engine.Host` 中除 `Signal`、`SignalForeground`、`DestroyContainer` 保持同步外，其余跨进程 Binder RPC（`Create`、`Start`、`Restore`、`Pause`、`Resume`、`Checkpoint`、`Delete`、`WriteCgroupControl`、`Add/RemoveNetworkInterface`、`Add/RemoveRoute`、`Connect`、`Redirect`、`Exec`、`Processes`、`Stats`、`StatPath`、`ArchivePath`、`ExtractToDir`）均为带 `ctx` 的 `suspend` 回调，直接接入 containerd task `ctx`。Kotlin 侧在挂起前以 `CoroutineStart.UNDISPATCHED` 同步 `adoptFd` 接管所有传入 FD；Go ↔ Go 共享的 PB 载荷（`Rootfs`、`ExecRequest`、`NetworkInterface`、`Route`、`ProcessList`、`ContainerStats`、`PathStat`、`ExtractOptions`、`FileOpResult`）经 `SentryControl` 以 `ByteArray` 零解包透传。

### 日志与 JSON 保留边界

Android 侧业务 Go 日志统一经 `framework/foundation/go/logcat` 调用 `liblog` 的 `__android_log_write`（Sentry 标签 `Sentry`，dockerd 标签 `dockerd`），不经 Kotlin 回调；业务 `c-shared` 库（`engine`/`sentry`）通过 `gobind_native_library` 的通用 `init_deps = ["//framework/foundation/go/logcat/stdioinit"]` 在启动时调用 `logcat.RedirectStdio()`（`unix.Pipe2(O_CLOEXEC)` + `unix.Dup3`），将 Go 运行时 stdout/stderr（含未捕获 panic 堆栈）与标准 `log` 包统一重定向至 logcat `GoLog` 标签，不影响宿主单测与独立 CLI。

JSON 仅保留在五处文本/配置边界：OCI `config.json` / `SentryArguments.specJson`、`RoleFactory` `KSerializer` / `EmployeeStore.arguments_json`（其中 `SentryArguments.rootfs` 以 Base64 编码的 Protobuf `Rootfs` 保存）、Docker `daemon.json` 及 `EngineControl` 镜像源探测结果、以及 `runsc state`/`list` 的 stdout 文本。rootfs 是调用方事先准备的[执行输入](../kernel/assets-and-rootfs.md)，绑定层不安装程序也不读取 App 示例资源。

---

## Kotlin ↔ Rust（`UniFFI 0.33` 与 `AIDL NDK Binder`）

全部 **9 个**宿主原生 Rust 库统一由 Bazel 驱动 `uniffi-bindgen`（`0.33.0`）在输出树生成私有 Kotlin 绑定（`uniffi_android_library` 默认可见性为 `//visibility:private`，由同域 Kotlin 模块封装或受控转出）；直接调用 Android NDK 系统库的 JNA 绑定统一收口于 `//framework/foundation/kotlin` 的 `com.github.asl.foundation.os` 子包（按 `.so` 命名：`LibBinderNdk` 调用 `libbinder_ndk.so` 的 `AIBinder_toJavaBinder`/`AIBinder_fromJavaBinder`/`AIBinder_decStrong`；`LibAndroid` 调用 `libandroid.so` 的 `ANativeWindow_*`）。Go 与 Rust 两侧均零 `<jni.h>`、不导出自定义 JNI 符号，共同复用统一锁定的 JNA `5.19.1` 运行时。

### 同步零 Tokio 导出（4 个库）

| 原生库与所属域 | 主要对象与方法 | 所有权与线程模型 |
|---|---|---|
| `framework/foundation/rust/jni`（`libasl.foundation.jni.so`） | `NativeSharedReader` / `NativeSharedWriter` / `openSharedByteStreamPair`；`NativeUnixSocket` / `NativeUnixServerSocket` | 供 `framework/foundation/kotlin`（`.io` / `.uds`）懒加载；`&[u8]`/`&mut [u8]` 零拷贝、`MmapGuard`、`OwnedFd` 与进程本地 `eventfd` 协同 `poll` 阻塞等待 |
| `runtime/executor/rust`（`libasl.executor.so`，`ExecutorRole`） | UniFFI `createExecutorBinder(maxThreads, trustedUid, cacheDir)` → `+1` `AIBinder*`；`IExecutor` `BnExecutor` 承载 `attach` / `createThread` / `filesUpdated` / `oneway setProcessName` / `oneway setProcessPriority` | `ExecutorRole` 经 `LibBinderNdk.toJavaBinder` 转为 `IBinder`；Sentry 经 `fromJavaBinder` 交 Go `BpExecutor` 独占接管并挂 `AIBinder_linkToDeath`。入参 FD 经 `dup_borrowed` 接管独立 `OwnedFd` |
| `runtime/display/rust/client`（`libasl.display.client.so`，前台显示客户端） | 同步 UniFFI + `DisplayActivity` `android_main`：直接生成 `com.github.asl.sys.display.client.DisplayInputClient`（含 `shutdown()`）与结构化值类型（`ImeViewport` / `CursorSpan` / `SafeInsets` / `TouchMode` / `TouchVisual` / `GestureFeedback` / `DisplayInputEvent`），由 `runtime/display/kotlin/client` 以 `DisplayActivity` 与 `DisplayClient` 闭环宿主表面、连接、剪贴板与事件流 | 独立 `ALooper` 线程处理原生触控/按键/`GameTextInput`，经 `SOCK_SEQPACKET` 直发至 `DisplayRole` 的 `InputHub` |
| `runtime/tpm/rust`（`libasl.tpm.so`，`TpmRole`） | `NativeTpmSession`：`open`、`shutdown`；同步回调接口 `TpmStateStore`（`load`/`store`/`delete`/`sealCheckpoint`/`unsealCheckpoint`） | 单容器独占进程（因 `libtpms` 进程全局 C 状态），单线程 Tokio 承载 `dev.asl.Tpm1` P2P D-Bus 服务，经同步 UniFFI 回调 Kotlin `EncryptedTpmStateStore` 完成 AndroidKeyStore 加解密，见[虚拟 TPM 2.0](../devices/tpm.md) |

### Tokio 异步导出（5 个库，`async_runtime = "tokio"`）

| 原生库与所属角色 | 主要对象与方法 | 所有权与线程模型 |
|---|---|---|
| `runtime/audio/rust`（`libasl.audio.so`，`AudioRole`） | `AudioServer`：`open`、`isIdle`、`nextActivity`、`setFocus`、`setCaptureAuthorized`、`shutdown`；回调 `AudioCallbacks`（`hasRecordAudioPermission`、`onCaptureDemand`） | `open`/`shutdown` 经 `spawn_blocking` 与互斥锁进入 PulseAudio 主循环；`isIdle`、`setFocus` 与 `setCaptureAuthorized` 无锁原子读写并唤醒播放/采集 `WakeEvent`，见[音频子系统](../media/audio.md) |
| `runtime/bluetooth/rust`（`libasl.bluetooth.so`，`BluetoothRole`） | `NativeBluetoothSession`（`open`/`push*`/`activeSessionCount`/`shutdown`）、`NativeStreamHandle`（`recv`/`send`/`closeStream`）与异步回调接口 `BluetoothHost` | `bt.sock` P2P D-Bus（`dev.asl.Bluetooth1`，`zbus 6.7.0` + `SCM_RIGHTS` `SOCK_SEQPACKET`）与 MGMT/SDP/BLE AD/流中继运行在 Tokio；全部 BlueZ 5.88 LGPL 对象（`libbluez_shared.so`）严格运行在唯一 `asl-bt-reactor` 线程，原生 Unix FD 不越界至 Kotlin，见[虚拟蓝牙](../devices/bluetooth.md) |
| `runtime/display/rust/server`（`libasl.display.so`，`DisplayRole`） | `NativeDisplaySession`：`open`、`gpuInfo`、`openInputChannel`、`attachWindow`、`detachWindow`、`updateScale`、`updateDisplayMetrics`、`updateSafeInsets`、`setViewport`、`setImeOcclusion`、`setClipboard`、`nextDisplayEvent`、`shutdown` | 窗口附着/分离异步投递到 `asl-vsync` 线程并等 `oneshot` 回执；`KmsServer` 与 `AgentBridge` 事件经 `mpsc` 以 `suspend` 回传 Kotlin，见[显示架构](../display/architecture.md) |
| `runtime/codec/rust`（`libasl.codec.so`，`CodecRole`） | `NativeCodecSession`：`open`、`isIdle`、`nextCodecEvent`、`nextVideoCommand`、`videoFillInputBuffer`、`videoCompleteCommand`、`videoOn{Input,Output,FormatChanged,Error}`、`videoHostClosed`、`shutdown` | 异步解码命令与回调复用 `CodecRole` 独占进程 `QueuedWork`，`videoFillInputBuffer` 经 `&mut [u8]` 零拷贝直填 `MediaCodec` `DirectByteBuffer`；编码由每实例独立 Rust NDK `AMediaCodec` GL 线程执行，见[硬件视频编解码](../media/codec.md) |
| `runtime/camera/rust`（`libasl.camera.so`，`CameraRole`） | `NativeCameraSession`：`open`、`onCpuFrame`、`updateStreamTransform`、`reportStreamError`、`activeStreamCount`、`shutdown`；异步回调接口 `CameraHost`（`onActiveStreamsChanged`、`startStream`、`stopStream`） | P2P D-Bus（`dev.asl.Camera1`）与多路扇出运行在 Tokio，经 UniFFI 0.33 异步 foreign trait `CameraHost` 直调 Kotlin 启停流；CPU 通路零拷贝传入回卷 `DirectByteBuffer` 经 `asl_libyuv` 写入预映射 `memfd`；HW 通路仅在活跃流期间维护 `MediaImageReader` + `asl-cam-gl-*` 线程，见[摄像头子系统](../media/camera.md) |

除轻量的 `libasl.foundation.jni.so`（不引入 `android_logger`，全部错误经强类型 UniFFI 异常上抛）外，其余业务 Rust 原生库在加载时均初始化 Android logcat 后端，不经回调回传日志。UniFFI 错误通过 `#[derive(uniffi::Error)]` 映射为强类型 Kotlin 异常，NDK Binder 通过 `ndk::ScopedAStatus`（`EX_SECURITY`/`EX_ILLEGAL_ARGUMENT`/`EX_ILLEGAL_STATE`）回传明确状态。

---

## P2P D-Bus 控制面契约（`contracts/dbus/`）

非实时跨进程控制面统一使用无 `dbus-daemon` 的点对点 D-Bus（`AF_UNIX SOCK_STREAM` + SASL `EXTERNAL` 同 UID 鉴权或 `ANONYMOUS` 跨 UID 绑定挂载鉴权 + 原生 `SCM_RIGHTS` FD 传递），以 `contracts/dbus/`（Rust `zbus 6.7.0` `#[zbus::interface]`）为唯一契约定义源：

- **Rust 服务端与客户端**：共用 `//framework/dbus`（`P2pDbusServer`、`AuthMode::{External,Anonymous}`、`syscalls::Errno` ↔ `dev.asl.Error.<NAME>` 双向映射）；Rust 客户端直接消费 `#[zbus::interface(proxy(...))]` 自动生成的强类型代理。
- **Go 客户端（Sentry）**：构建期由 `//contracts/dbus:dbus_introspect` 从 `zbus` trait 直接导出标准 freedesktop Introspection XML（零手写 XML），交通用 Bazel 规则 `//bazel/rules:dbus_go.bzl` 驱动上游 `dbus-codegen-go` 生成强类型 `godbus/dbus/v5` 客户端与信号解码器，由 `hostdev.DialP2pDbus` / `DbusErrToErrno` / `TakeUnixFD` / `TakeOptUnixFD` 统一管理鉴权、单例自愈、FIFO FD 安全信号派发与 `FD_CLOEXEC`。

| 接口与对象路径 | 消费双端 | 说明 |
|---|---|---|
| `dev.asl.Bluetooth1`（`/dev/asl/Bluetooth`） | Sentry `extensions/bluetooth` ↔ `BluetoothRole` | 控制器管理与流建链控制面；实际 MGMT/ATT/RFCOMM/L2CAP 数据通道由 `SCM_RIGHTS` 传递 `SOCK_SEQPACKET` FD |
| `dev.asl.DisplayAgent1`（`/dev/asl/DisplayAgent`） | 客体 `asl-guest-agent` ↔ `DisplayRole` `AgentBridge` | 输入法、光标/遮挡、双向剪贴板、输出管理、软键盘开关与防休眠 |
| `dev.asl.Tpm1`（`/dev/asl/Tpm`） | Sentry `extensions/vtpm` ↔ `TpmRole` | TPM 2.0 原始帧透传及 D-Bus 字节数组（`ay`）热快照/恢复 |
| `dev.asl.Camera1`（`/dev/asl/Camera`） | Sentry `extensions/v4l2` ↔ `CameraRole` | 虚拟摄像头列表、流启停、帧就绪与错误信号、跨进程 AHB 池注册 |
| `dev.asl.Codec1`（`/dev/asl/Codec`） | Sentry `extensions/v4l2` ↔ `CodecRole` | `/dev/video32` 解码与 `/dev/video33` 编码控制、码流/帧队列与 AHB 池化交付 |

60/120 Hz 实时显示与渲染数据面（`KmsServer` 逐帧扫描输出、`InputHub` `evdev` 直投、`Kumquat` 3D 渲染环、`AhbPool` 侧通道）保留二进制 `SOCK_SEQPACKET`：真机 A-B-A 对照实测显示，将 `KmsServer` 迁至 D-Bus 会引入 `+0.35–1.10 ms` 逐帧回退（超过 0.3 ms 性能门禁），因此 `KmsServer` 保持 `contracts/abi/rust/kms`。

---

## Protobuf 与二进制 ABI 契约

所有跨语言运行期 Protobuf schema 统一放在 `contracts/proto/asl/`，通用 `gobind` IR schema 放在 `contracts/proto/gobind/ir.proto`（独立于 `//contracts/proto:all_protos`，不混入 `devtools/python/cli`）；Go、JVM、Python（`devtools/python/cli`）与 Rust 全部由 Bazel 从同一来源在输出树中生成，源码树零落盘，仓库亦无 `.pb.cc` 生成物。

### 二进制 ABI 契约与代码生成工具

跨组件二进制/线协议 ABI 统一维护在 `contracts/aidl/executor/`、`contracts/abi/go/{hosted,netring}/` 与 `contracts/abi/rust/{input,kms,shim}/`（共 **6 套**），由专用代码生成工具在构建期单向同步：

- **Go ↔ Kotlin**：`contracts/proto/gobind/ir.proto`（`:gobind_ir_go` / `:gobind_ir_java`）+ `tools/gobind/{go,kotlin}`（Go 提 IR 与固定 2 文件纯 C ABI 桥 + KotlinPoet 2.5.0 纯 Kotlin 生成器）+ `framework/gobind/{go,kotlin}` + `tools/goexport` 与 `//bazel/rules:gobind.bzl`（`gobind_extract`、`gobind_kotlin_codegen`、`gobind_native_library`、`gobind_android_library`、`gobind_jvm_test_bindings`）；
- **Rust ↔ Kotlin**：`tools/uniffi-bindgen` 驱动 9 个宿主原生 Rust 库生成私有 Kotlin 绑定；
- **Go ↔ Rust 二进制 ABI**：`tools/hosted-abi` 从 `contracts/abi/go/hosted`（Go 源）生成 Rust 常量与偏移核对；`tools/abi-codegen` 从 `contracts/abi/rust/{shim,kms,input}`（Rust 源）生成 Go 常量与结构体。

```mermaid
flowchart TB
    Proto["contracts/proto/asl/<br/>唯一 Protobuf 契约源（输出树同源生成）"]
    Proto --> BazelGo["Go：protoc + protoc-gen-go"]
    Proto --> BazelJvm["JVM：protoc + grpc-java/kotlin"]
    Proto --> BazelPy["Python：protoc + pyi + grpclib"]
    Proto --> Prost["Rust：prost-build + 唯一 protoc"]
    BazelGo --> Core["//contracts/proto:hosted_go<br/>runtime/engine/go · runtime/sentry/go"]
    BazelJvm --> AndroidConsumers["runtime/sentry/kotlin · runtime/engine/kotlin<br/>devtools/kotlin"]
    BazelPy --> DevTools["devtools/python/cli<br/>Cosmo Python Fat APE"]
    Prost --> Rust["foundation/rust/jni · core/rust"]
```

- **Go（`//contracts/proto:hosted_go`）**：Bazel 通过 `//bazel/rules:go_proto.bzl` 直接调用固定版本 `protoc` 与 `protoc-gen-go` 生成 `contracts/proto/asl/hosted` Go 代码喂给 `rules_go`，由 `runtime/engine/go` 与 `runtime/sentry/go` 共用。
- **JVM / Kotlin（`//contracts/proto:hosted_jvm` 与 `//contracts/proto:devtools_jvm`）**：`//bazel/rules:jvm_proto.bzl` 复用仓库唯一 `protoc`、gRPC Java 与 gRPC Kotlin 插件分别生成纯 Protobuf `hosted_jvm`（供 `base` 的 `//contracts/parcel/hosted`、`//runtime/sentry/kotlin`、`//runtime/engine/kotlin` 消费，零 gRPC 传递依赖）与含 gRPC Stub 的 `devtools_jvm`（仅供可选 `split_devtools` 的 `//devtools/kotlin` 消费）。
- **Python（`devtools/python/cli`）**：Bazel 从只读 `3rdparty/gvisor` 提取 `SandboxOptions` 原始描述符（`sandbox_options.binpb`），单次调用唯一 `@protobuf//:protoc` 与 `grpclib.plugin.main`，同时传入 `//contracts/proto:all_protos` 与 `--descriptor_set_in`，一次性产出全部 `*_pb2.py`、`*_pb2.pyi` 与 `*_grpc.py`（`DevToolsEdgeBase`/`DevToolsEdgeStub`），供 Fat APE 与 `mypy --strict` 消费。
- **Rust**：`framework/foundation/rust/jni` 与 `runtime/executor/rust` 的构建期代码生成调用 `prost-build` 并使用 Bazel 提供的唯一预编译 `protoc`（禁止 `protoc-bin-vendored`），运行时只依赖 `prost`，不将 `protoc` 放进 APK。

工具版本分别由 [MODULE.bazel](../../../MODULE.bazel)、[bazel/toolchains/android_versions.bzl](../../../bazel/toolchains/android_versions.bzl)、[Cargo.lock](../../../Cargo.lock) 与 [uv.lock](../../../uv.lock) 固定。

| schema（位于 `contracts/proto/asl/`） | 消费端与职责 |
|---|---|
| `devtools/edge.proto` | Python（`devtools/python/cli`）/ JVM（`devtools/kotlin`）；`DevToolsEdge` 双向流与 `runsc`/`display` 命令帧，见[启动握手与流协议](../devtools/protocol.md) |
| `hosted/bindings.proto` | Go / JVM / Python；`ExecRequest`、`ProcessList`、`MemoryUsage`（[容器内存用量](../kernel/capabilities.md#内存文件与用量)）、`ContainerStats`、`NetworkInterface`、`Route`、`ExecutorUsageSnapshot` 等共享结构 |
| `hosted/stream.proto` | Go / Rust（`framework/foundation/rust/jni`）；[`SharedReadableChannel`/`SharedWritableChannel`](binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) 的 `SOCK_SEQPACKET` 控制帧 |
| `hosted/trace.proto` | Go / JVM / Python；gVisor seccheck 事件会话配置 |
| `hosted/executor.proto` | Go / JVM / Rust（`runtime/executor/rust`）；[Executor 引导、就绪与映射批次协议](executor-channel.md#引导消息与就绪握手) |
| `gobind/ir.proto`（位于 `contracts/proto/gobind/`） | Go（`:gobind_ir_go` → `tools/gobind/go`）/ JVM（`:gobind_ir_java` → `tools/gobind/kotlin`）；双 Action `gobind` 中间表示契约，独立于 `asl/**` 与 `:all_protos` |
| `sandboxexec/proto/sandbox_options.proto`（`3rdparty/gvisor` 只读描述符） | Python（`devtools/python/cli`）；`devtools runsc sandboxexec --options` 的 textproto / 二进制解析 |
