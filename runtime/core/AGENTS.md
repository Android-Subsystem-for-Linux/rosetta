# runtime/core 的约定

本文件是 `runtime/core/{assets,sentry}/`（Go）、`framework/foundation/{jvm,go,rs}/`（跨语言基础底座）、`framework/{decorfs,gobind,netstack}/`（中立 Go/绑定基础设施）、`framework/binder/`（通用协程 Binder RPC 框架）、`framework/process/`（通用多进程 Boss/Employee 框架）与 `runtime/core/android/`（Kotlin）的模块规则，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。容器引擎域见 [runtime/engine/AGENTS.md](../engine/AGENTS.md)，gVisor 分支本身的规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)，执行端见 [runtime/core/shim/AGENTS.md](shim/AGENTS.md)。

## `platform/asl` 执行平台

- `runtime/core/sentry/pkg/sentry/platform/asl` 是面向 Android Hosted 执行器（`runtime/core/shim`）的原生 gVisor `platform.Platform` 实现，与执行端通过单一连续共享内存协议区（`contracts/abi/hosted`）交接映射命令、Context 分派与亲和门铃状态。轮询与休眠时长按运行时测量自适应，不写死静态长自旋。
- 共享协议布局与常量唯一定义在 `contracts/abi/hosted/wire.go`，由 `//tools/hosted-abi` 在编译期生成给 Rust；两侧不手写重复结构镜像。映射 FD、线程创建、进程名、优先级正向降权（`setProcessPriority`）及 procfs 压力采样句柄交接由 `contracts/abi/executor` 的 `IExecutor` NDK Binder 承载；中断与强制终止使用由 executor 自行绑定线程/进程身份的信号 pipe。
- DBT 的代码缓存一致性与整窗 `munmap` 清理归执行端，不添加内核通知、写入协调或专用重置 RPC。
- 扩展平台与协议契约前先核对能否在现有机制或执行端内解决；确需变更时同步更新 `contracts/abi/hosted`、双端实现与文档。

## 进程与 Boss / Employee

- `BossService` 是唯一 FGS，位于 `:boss`，只管理 Employee 进程树：创建、停止、父进程死亡时级联停止后代、命名顶层 Employee 的死亡记录、组件压力和常驻工种；不认识容器、Docker、runsc 或 APK 资产。`DevToolsProvider`（`//devtools/android`）与 `AssetFileProvider`（`//runtime/core/android`）均驻留 `:boss` 进程以复用唯一 FGS 生命周期避免 Android 14+ Cached App Freezer 冻结，代码与作用域与 Boss 严格隔离。
- 容器引擎是常驻工种 `engine`，独占一个 Employee 进程，task 的 Sentry 是它的子进程；runsc 的容器是以容器 ID 命名的顶层 Sentry。engine、`DevToolsProvider` 与 App 直接调用 `SentryControl`，Sentry 经自己的 `EmployeeHost` 创建 executor 子进程。
- content 触发连接：`DevToolsProvider.openFile` 同步登记会话并立即返回 `AttachResult.accepted`，随后建立唯一一条认证 gRPC 流；Provider 用 Application Context 维护唯一共享 `flags=0` 绑定（不使用 BIND_AUTO_CREATE，死绑定先解除后重绑），Boss 未就绪时经 gRPC `StartBoss` 通知宿主机执行 `adb shell am start-foreground-service`。启动重试有总期限；业务 Start 的首次发送是提交边界，之后不重放。
- Boss 内部初始化沿用原管理调用的等待，不新增状态接口。命令、参数和 stdio 统一走 gRPC，不在 Provider 复制命令方法，不增加 runsc status 子命令。
- 组件选择只在 Kotlin 里做；Go/Rust 不理解 Employee 槽位。sentry 持有到 executor（含空闲 stub）的重要绑定；宿主文件系统在同一 Sentry 进程内。
- 两层进程架构（Employee / Trade）：

| 层次 | 模块与包 | 核心职责与类型 |
|---|---|---|
| 基础底座 | `framework/foundation/jvm`（`com.github.asl.foundation`，含 Rust `libasl.foundation.jvm.so`） | `ApkServiceLoader`、`RuntimePermission`/`RuntimePermissionRegistry`、`KeyStoreEnvelope`、`QueuedWork`、`SystemCleaner`（API 33+ 委托系统 `SystemCleaner`，API 29–32 零独占线程协程回收）、`.sys`（`LibAndroid`/`LibBinderNdk` JNA 互操作）、`.io`（`IoUtils` 与共享内存字节通道 `SharedReadableChannel`/`SharedWritableChannel`）及 `.uds`（Rust AF_UNIX `UnixSocket`/`UnixServerSocket`） |
| 跨进程契约 | `contracts/parcel/{process,hosted,display,tpm}`（`com.github.asl.parcel.*`） | 中立跨进程 Parcel 数据与启动参数：`EmployeeId`/`EmployeeLaunch`/`EmployeeRef`/`EmptyArgument`、`SentryState`/`SentryArguments`/`ExecutorArguments`、`DisplayArguments`/`DisplayState`、`TpmArguments`/`TpmContainerCleaner` |
| 协程 Binder RPC | `framework/binder/{annotations,ksp,runtime}`（`com.github.asl.binder`） | `@BinderService`/`@Oneway` 注解、KSP2 生成器、单例回包路由 `BinderReplyRouter`、`BinderRpcClient`/`BinderRpcStub`、`BinderCallbackRegistry` 与 `DeathHandle` |
| 进程与工种框架 | `framework/process/{annotations,ksp,runtime}`（`com.github.asl.process`，零 Protobuf 依赖） | `BossService`、`BossClient`、`BossFgsController`、`EmployeeService`、512 槽位 KSP 组件池、`EmployeeManager`、`EmployeeTree`、`EmployeeStore`、`BossDatabase`（`boss.db`）、`TradeFactoryRegistry`、`ServiceBinding`、`Trade`/`TradeFactory`/`TradeLaunchPolicy`/`EmployeeEnvironment` 及 `Boss`/`EmployeeControl`/`EmployeeHost` |
| 核心与外挂工种 | `//runtime/core/android`（`com.github.asl.sys.core`）；`//runtime/engine/android`（`com.github.asl.sys.engine`）；`//runtime/{audio,bluetooth,camera,codec,display,tpm}/android` | 核心 `sentry`/`executor` 工种与资产桥接；可选上层引擎工种 `engine` 单向消费 `//runtime/core/android` 公开 `SentryControl` 契约与 `//framework/gobind`；下游外设/媒体外挂工种只依赖 `//framework/{foundation/jvm,binder/runtime,process/runtime}` 与各自 `//contracts/parcel/*`（不依赖 `//runtime/core/android`） |

  - **SPI 与 DI 接入**：所有工种通过 `@AutoService(TradeFactory::class)` 注册，由 `ApkServiceLoader` 发现并经 Hilt `ProcessModule` 以 `@Singleton TradeFactoryRegistry` 注入（不维护静态单例）；`EmployeeService` 作为 512 个 KSP 子类的基类使用 Hilt `@EntryPoint`（`EmployeeEntryPoint`）而非 `@AndroidEntryPoint`。
  - **命名与状态**：子 Employee 可携带全局唯一 `name` 供 `Boss.find` 查找，死亡时直接退役（仅顶层非持久化命名 Employee 保留 `DEAD` 退出码记录）；Trade 持有 Context、参数与作用域，业务可自行使用 DB，框架不强制 Room/DAO。
- Employee 使用普通应用 UID，每个活进程只装一个固定工种（核心有 `sentry`、`executor`，可选上层引擎工种 `engine`，可选下游外设/媒体工种 `audio`、`bluetooth`、`camera`、`codec`、`display`、`tpm`），工种不混载、不互换。新工种实现 Trade 与公开无参 Factory 并标注 AutoService 即可接入；不维护中央工种枚举、创建用的 `when` 或参数/endpoint 联合类型，不复制进程管理链。不使用 isolated 组件、probe 或内存能力服务；不添加 prepared/cancel 地址空间接口。
- KSP 只生成普通 Service 子类、进程名与索引。统一 EmployeeService 组件池上限 512。
- 允许 Employee 进程的预创建、预热与复用池，用于降低 fork 等热路径上的进程出生等待。进程池与补位策略归框架的进程管理，Android 生命周期、AMS 绑定与 Service 细节隔离在读端适配层，业务 Trade 不感知池的存在；池的深度、淘汰与上限须有依据并可在压力下回收。
- 空闲 stub 属于原 sentry，仍占 Employee 组件；清理完成的实例按并发峰值的自适应目标（`ceil(peak/2)`，下限 1、上限 8）保留，并按空闲时长（45 s / 最热 90 s）两级淘汰。组件压力与容器关闭沿现有路径回收；高频借出/归还不写 Room、不调 Binder。sentry 只保存 executor 多实例集合。
- Boss 的启动记录是生命周期身份的权威来源；活进程的工种、父进程与启动配置固定。EmployeeService 提供共同的 `EmployeeControl` 连接/自终止，业务走工种专属接口；每个 Employee 只凭自己的 `EmployeeHost` 管理子进程，executor 不接收全局管理或注册 Binder，也不自注册。认养沿进程树核对原 Binder、固定描述与出生令牌，初始化与重连分开；PID/UID/令牌不作为防御同 UID 恶意代码的凭证。

## 资源

- 容器 `/mnt/asl` 挂载路径常量与 `SourcePath` 定义在零依赖、零 `embedsrcs` 的 `runtime/core/assets`（供 `engine` 与 `sentry` 共用）；EROFS 镜像载荷与 `Resources` 抽象/`ResourceManager` 由 `runtime/core/sentry/assets` 管理，业务层只访问抽象，不识别或直接引用 mobile/embed 后端。后端由构建或入口明确选择，不按 GOOS 或读取错误猜测。
- Android APK 产物（`asl_mobile_assets`）的资产读取与挂载：
  - **单一 EROFS 镜像只读挂载**：全部客体静态载荷（`opt/{audio,codec,glibc,graphics,init,xta64}`）与运行期空挂载点（`run/{display,pulse,xdg}`）在构建期由 `//tools/erofs-packer`（基于 `github.com/erofs/go-erofs`）打包为确定性、无压缩、16 KiB 块大小（`blkszbits = 14`）的单一镜像 `assets/mnt.erofs`（ZIP `STORED`），POSIX 权限位、符号链接与空目录直接由 EROFS inode 表达，不生成 `.metadata`、不在 APK 内保留散装 `assets/mnt/` 目录树，也不解包到宿主目录。
  - **未修改上游 `fsimpl/erofs` 挂载**：Sentry 在 `boot.New` 调用 `Resources.OpenImageFD()` 获取偏移为 0 的镜像 FD，经未修改上游 gVisor `pkg/sentry/fsimpl/erofs` 构造只读断开挂载并挂入容器 `/mnt/asl/`（OCI 只读 bind 落在 `<dataDir>/assets/...` 时如 `--init` 直接从中派生子挂载）；`decorfs` 不承载 APK 资源挂载。
  - **单 FD 交付与回退**：`mnt.erofs` 由 `runtime/core/android` 驻留 `:boss` 进程的 `AssetFileProvider`（非导出 `ContentProvider.openFile`）缓存唯一原件 FD 至进程退出并对外交付副本——AppFuse 可用且允许只读共享映射时保留偏移为 0 的代理 FD（并回收 `<cacheDir>/asset-fd/`），否则按安装 APK 元数据指纹经 `AtomicFile` 原子落盘至 `<cacheDir>/asset-fd/<apkTag>/` 持久化复用并清理旧版本目录；映射能力在 `AssetFileProvider` 判定，Go 侧不探测。
- 非 APK（standalone）程序与测试使用编译时 `go:embed mnt.erofs` 的同源 EROFS 镜像，写入匿名 memfd 交付 `OpenImageFD()`；不保留 `ROSETTA_X64LOADER_DIR`/`os.Open` 目录入口。standalone 的 embed 验证不能代替 APK assets API 验证。
- Introspection XML、文本配置等外部资源保持独立文件与单一资源源目录，不手工内联，不用环境变量或宿主目录 fallback。
- 资源来源不随内存文件或工种重构改变；任何冲突立即报告并取得确认。

## 文件元数据

- 宿主文件存储与元数据引擎（`Host`/`HostFile`、256 桶锁、`AFS2`/`AFM2`、`l2s`、`Scrub` 与内化 API 29 `statx`）由零 gVisor 依赖的 `framework/decorfs/` 唯一定义，供 `runtime/engine/native` 与 `runtime/core/sentry/pkg/sentry/fsimpl/decorfs`（薄 gVisor VFS 适配层）共用；宿主 FD 保存真实内容、inode、mode、大小和时间，稀疏 owner、guest xattr 与 l2s 计数存在与 `files/` 同级的 `decorfs/`（`state` 页 + `buckets/000..255/`，最终一致性布局，不写跨步待办事务日志，由启动 Quick Scrub 与定期/崩溃后全量 `Scrub` 校准修复并回收死槽）。没有独立 FileBackend、Gofer 文件进程、LISAFS 文件通道或树内可选后端回退。
- 容器 rootfs 与 overlay 镜像层使用 `Exclusive` VFS 缓存（正/负 dentry、元数据、dirents 与 xattr，借每桶 `attrEpoch` 检测跨挂载变更）；OCI bind 挂载使用 `Shared` 重验证模式。
- 虚拟所有权/xattr 以真实 dev/ino 关联，不含 container_id；跨容器 hardlink/bind/l2s 共享，容器启停和删除不清文件属性。原 inode 仍由名字、FD 或映射持有时属性继续有效；确认新 inode 创建时仅在存在旧槽或非默认 owner 时才取子桶 EX 重置。宿主绕过 decorfs 的删除重建保留同类限制；不为此增加 generation/btime 检验框架、标记、内核通知、轮询、逐 I/O 查询或进程 abort。

## 内存

- 动态 MemoryFile 直接使用普通 memfd，创建失败返回错误；没有普通文件降级、后端选择、探测或专用目录/锁/残留清理。
- 不删除上游 pgalloc 的通用能力，也不删除独立的 Android statx/membarrier/I/O 兼容。
- 内存以最后一个 FD/映射释放为准；不承诺只重启 Boss 就能全部回收。

## Go

- 全仓 Go 代码收口于根 `go.mod` 单根 monorepo（仅 `tools/stateify/go.mod` 独立隔离），Go Protobuf 单源位于 `//contracts/proto:hosted_go`（通用 `gobind` IR 位于 `//contracts/proto:gobind_ir_go`）。核心执行层由 `runtime/core/assets`（纯路径常量）、`runtime/core/sentry`（容器内核工种，产出 `libasl.core.sentry.so`，零 Moby/BuildKit/Containerd 依赖）、`runtime/core/shim`（Rust 执行端，产出 `libasl.core.shim.so`）与 `runtime/core/android`（消费 `:sentry_gobind`、`:shim_uniffi` 与 `//framework/gobind` 的纯 Kotlin Android 壳）对称构成；可选容器引擎工种位于 `runtime/engine/{native,android}`（产出 `libasl.engine.so`，零 gVisor 内核/`libbinder_ndk`/`libc++_shared.so` 依赖）。原生库、纯 Kotlin 绑定与 EROFS 资产均由 Bazel 在同仓库依赖图中直接组装进 APK。`IExecutor` NDK Binder 客户端使用 `contracts/abi/executor/` 下的唯一 `IExecutor.aidl`（`package com.github.asl.abi.executor`）经 `aidl_ndk_library`（`aidl --lang=ndk --min_sdk_version=29`）生成的 C++ `BpExecutor`，由薄 cgo C++ 桥接调用。内核与平台原生能力用 cgo 直接调用；不要在 Kotlin 或 Java 里重写一遍再回传给 Go。设备 API 级别缓存、liblog 写入与业务 `c-shared` stdio 重定向（`framework/foundation/go/logcat` 及 `framework/foundation/go/logcat/stdioinit`）、进程显示名写入（`framework/foundation/go/proctitle`）都属于这一类。
- 全 APK 共享唯一的 `//framework/gobind` 双端运行时——Kotlin 侧手写 `kt_android_module`（`GoRuntime`、8 槽有界无锁池 `GoCallFrame`、原生字节序 `GoBufferWriter`/`GoBufferReader` 与 `GoException`，复用统一锁定的 JNA `5.19.1`，提供单进程单 Go 库加载守卫 `GoRuntime.load` 并直接委托 `//framework/foundation/jvm` `SystemCleaner` 回收原生句柄）与 Go 侧手写 `//framework/gobind/rt`（`package gobindrt`，`sync.Pool` 帧池、`binary.NativeEndian` 编解码与 LP64 零隐性 cgo 原语）——通过 `//bazel/rules:gobind.bzl` 的双 Action 管线（`gobind_extract` 仅生成 `gobind_main.go` + `gobind_bridge.go` / `gobind_native_library` + `gobind_kotlin_codegen` / `gobind_android_library`）与 `//tools/gobind/{extract,codegen}` 支撑多 Go 工种按纯 C ABI（零 `<jni.h>`）编译为独立 `.so`（受 Go `c-shared` 单进程单运行时约束，单进程终生只加载一个 Go 工种 `.so`；业务 `.so` 通过 `init_deps = ["//framework/foundation/go/logcat/stdioinit"]` 重定向 stdout/stderr 与标准 `log` 至 logcat `GoLog`）。Go 导出面使用显式指令（`//gobind:export`、`//gobind:object`、`//gobind:record`、`//gobind:direct <param>`），原生以 `ctx context.Context` 表达双向可取消 `suspend` 协程（零中间 Java 与异步包装样板）；同步/异步标量与句柄直走寄存器，≤ 4080 B 变长载荷经 `GoCallFrame` 原地写回（零 `C.malloc` / 零二次 `gobind_free`），Kotlin → Go 的 `[]byte` 在 Go 入口同步解码拷贝进 Go 堆，空切片严格映射为非空 `ByteArray(0)`，同步热路径可通过 `//gobind:direct` 传 `DirectByteBuffer` 零拷贝访问；双向协程均遵守无条件入场契约（Go 调用 Kotlin 前自行检查 `ctx.Err()`，一旦调用即保证 Kotlin `CoroutineStart.UNDISPATCHED` 前段完成 `adoptFd` 与 `try/finally` 闭环），无 `error` 返回值的同步 Kotlin 回调抛异常时在 Go 侧显式 `panic` 传播而不静默吞错，且 Go 侧在取消竞态下优先保留成功返回值以防 FD 或句柄泄漏。

## Kotlin

- `runtime/core/android` 的 Kotlin 部分负责各 Trade 实现，全部在 `com.github.asl.sys.core` 包；通用进程架构层在 `framework/process/runtime`（`com.github.asl.process`）。原生交互优先使用满足功能要求的 Android SDK 公开 API。功能需要隐藏 API 时，优先使用相应的隐藏 API。需要直接调用原生接口时，使用已授权的 JNA。替换既有接入以实际问题或功能需求为依据。
- BossService 与 EmployeeService 继承 `androidx.lifecycle.LifecycleService`，以 `lifecycleScope` 为生命周期根；EmployeeManager 直接使用父 Scope 的 Job，不另建管理器 Job。确需独立关闭的子作用域必须显式挂到父 Job；同步 Binder 桥接不剥离父 Job。`EmployeeService.terminate()` 直接 `Process.killProcess` 不触发 `onDestroy()`，所有 Trade 资源必须在 `Trade.close()` 中显式同步释放。
- 管理链、DAO、事务、等待、跨进程协程 RPC（`framework/binder` 的 `@BinderService` + `BinderReplyRouter`）与反向 gobind 代理（直接实现生成的 Kotlin `interface`，其 `ctx context.Context` 方法原生生成为 `suspend fun`）统一使用挂起函数与协程 Mutex。所有产品 Binder 服务端禁止使用 `runBlocking`：阻塞/挂起/I/O 接口声明为 `@BinderService` 内的 `suspend fun`，由 KSP 生成的 `BinderRpcStub` 派发至 `scope`，纯内存瞬时热路径声明为普通同步函数直接由 `BinderRpcStub.dispatchSync` 统一映射异常；`runBlocking` 只用于不可避开的 Android 框架同步回调（如 `ContentProvider.openFile`、`SurfaceHolder.Callback.surfaceDestroyed`）与测试，不在挂起领域或反向 gobind 回调里使用。Binder 的 UID/PID 在进入协程前同步捕获。
- Parcelable 只用于 IPC，不把 Parcel 字节持久化；Employee 参数由 Factory 提供 KSerializer，用 kotlinx.serialization 存为 JSON。
