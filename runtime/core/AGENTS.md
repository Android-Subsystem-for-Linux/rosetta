# runtime/core 的约定

本文件是 `runtime/core/sentry/`（Go）、`framework/binder/`（通用协程 Binder RPC 框架）、`framework/worker/`（通用多进程 Worker 框架）与 `runtime/core/android/`（Kotlin）的模块规则，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。gVisor 分支本身的规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)，执行端见 [runtime/core/shim/AGENTS.md](shim/AGENTS.md)。

## systrap

- `runtime/core/sentry/pkg/sentry/platform/systrap` 是有意保留的上游副本，只在 hosted 接缝上定制，其余部分贴近上游。轮询与休眠时长允许偏离上游，但必须按运行时测量自适应，不写死新的固定值。用 `bazel run --config=local //tools/systrap-sync -- diff` 审计偏离，用 `bazel run --config=local //tools/systrap-sync -- merge OLD NEW` 同步上游。
- 消息、寄存器布局、Context、队列、futex 与映射顺序保持上游，不自建替代协议。与原生 stub 的映射 FD、进程名及压力通知差异由 `IExecutor` / `IExecutorObserver` NDK Binder 补齐；中断与强制终止使用线程创建/引导时交付、由 executor 自行绑定线程/进程身份的信号 pipe。
- 执行端在 AMS 创建的 executor 进程里复刻上游 stub 的执行环境，让 Sentry 尽量运行原版代码；bug 优先隔离在执行端。
- DBT 的代码缓存一致性由执行端承担，不添加内核通知、systrap 写入协调或替代协议。
- 考虑任何内核或 systrap 功能扩展前，先核对能否在用户态实现；仍然必要时，向用户提交依据与方案，取得明确授权后才修改。

## 进程与 Worker

- SupervisorService 是唯一 FGS，位于 `:supervisor`，只管理 Worker 进程树：创建、停止、父进程死亡时级联停止后代、命名顶层 Worker 的死亡记录、组件压力和常驻角色；不认识容器、Docker 或 runsc。`DevToolsProvider` 属于 `//devtools/android`，运行在 `:supervisor` 进程以复用唯一 FGS 生命周期避免 Android 14+ Cached App Freezer 冻结，仅经公开 `@BinderService` 接口使用管理能力，不依赖 Supervisor 内部对象或私有作用域。
- 容器引擎是常驻角色 `engine`，独占一个 Worker 进程，task 的 Sentry 是它的子进程；runsc 的容器是以容器 ID 命名的顶层 Sentry。engine、`DevToolsProvider` 与 App 直接调用 `SentryControl`，Sentry 经自己的 `WorkerHost` 创建 executor 子进程。
- content 触发连接：`DevToolsProvider.openFile` 同步登记会话并立即返回 `AttachResult.accepted`，随后建立唯一一条认证 gRPC 流；Provider 用 Application Context 维护唯一共享 `flags=0` 绑定（不使用 BIND_AUTO_CREATE，死绑定先解除后重绑），Supervisor 未就绪时经 gRPC `StartSupervisor` 通知宿主机执行 `adb shell am start-foreground-service`。启动重试有总期限；业务 Start 的首次发送是提交边界，之后不重放。
- Supervisor 内部初始化沿用原管理调用的等待，不新增状态接口。命令、参数和 stdio 统一走 gRPC，不在 Provider 复制命令方法，不增加 runsc status 子命令。
- 组件选择只在 Kotlin 里做；Go/Rust 不理解 Worker 槽位。sentry 持有到 executor（含空闲 stub）的重要绑定；宿主文件系统在同一 Sentry 进程内。
- 两层进程架构（Worker / Role）：
  - **通用框架层**：`framework/binder/{annotations,ksp,runtime}`（包 `com.github.rosetta.binder`）承载纯 Kotlin `@BinderService`/`@Oneway` 协程 Binder RPC 注解、KSP2 生成器、多路复用回包路由 `BinderReplyRouter`、`BinderRpcClient`/`BinderRpcStub` 与 `BinderCallbackRegistry`；`framework/worker/{annotations,ksp,runtime}`（包 `com.github.rosetta.worker`）承载 `SupervisorService`、`WorkerService`、组件池（KSP）、`WorkerManager`、`WorkerTree`、`WorkerStore`、`SupervisorDatabase`（`supervisor.db`）、`RoleFactoryRegistry`、`ApkServiceLoader`、`IOUtils`、`QueuedWork`、`ComponentService`、`ServiceBinding`、`Role`/`RoleFactory`/`WorkerEnvironment` 及全部通用契约（`SharedByteStream`/`WorkerId`/`WorkerLaunch`/`Supervisor`/`WorkerControl`/`WorkerHost`）。
  - **业务角色层**（`//runtime/core/android`，包 `com.github.rosetta.sys.core`）：只保留核心角色实现（`engine`、`sentry`、`executor`）及其辅助类与 Go/资产；外挂可选角色模块（`//runtime/audio/android`、`//runtime/display/android`）同样只依赖 `//framework/worker/runtime` 与 `//framework/binder/runtime`。
  - **SPI 与 DI 接入**：所有角色通过 `@AutoService(RoleFactory::class)` 注册，由 `ApkServiceLoader` 发现并经 Hilt `WorkerModule` 以 `@Singleton RoleFactoryRegistry` 注入（不维护静态单例）；`WorkerService` 作为 512 个 KSP 子类的基类使用 Hilt `@EntryPoint`（`WorkerEntryPoint`）而非 `@AndroidEntryPoint`。
  - **命名与状态**：子 Worker 可携带全局唯一 `name` 供 `Supervisor.find` 查找，死亡时直接退役（仅顶层非持久化命名 Worker 保留 `DEAD` 退出码记录）；Role 持有 Context、参数与作用域，业务可自行使用 DB，框架不强制 Room/DAO。
- Worker 使用普通应用 UID，每个活进程只装一个固定角色（核心有 `engine`、`sentry`、`executor`，外挂可选角色有 `audio`、`display`），角色不混载、不互换。新角色实现 Role 与公开无参 Factory 并标注 AutoService 即可接入；不维护中央角色枚举、创建用的 `when` 或参数/endpoint 联合类型，不复制进程管理链。不使用 isolated 组件、probe 或内存能力服务；不添加 prepared/cancel 地址空间接口。
- KSP 只生成普通 Service 子类、进程名与索引。统一 WorkerService 组件池上限 512。
- 允许 Worker 进程的预创建、预热与复用池，用于降低 fork 等热路径上的进程出生等待。进程池与补位策略归框架的进程管理，Android 生命周期、AMS 绑定与 Service 细节隔离在读端适配层，业务 Role 不感知池的存在；池的深度、淘汰与上限须有依据并可在压力下回收。
- 空闲 stub 属于原 sentry，仍占 Worker 组件；清理完成的实例按并发峰值的自适应目标（`ceil(peak/2)`，下限 1、上限 4）保留，并按空闲时长（45 s / 最热 90 s）两级淘汰。组件压力与容器关闭沿现有路径回收；高频借出/归还不写 Room、不调 Binder。sentry 只保存 executor 多实例集合。
- Supervisor 的启动记录是生命周期身份的权威来源；活进程的角色、父进程与启动配置固定。WorkerService 提供共同的 `WorkerControl` 连接/自终止，业务走角色专属接口；每个 Worker 只凭自己的 `WorkerHost` 管理子进程，executor 不接收全局管理或注册 Binder，也不自注册。认养沿进程树核对原 Binder、固定描述与出生令牌，初始化与重连分开；PID/UID/令牌不作为防御同 UID 恶意代码的凭证。

## 资源

- assets 资源统一由 `runtime/core/sentry/assets` 的 Resources 抽象与 ResourceManager 管理；业务层只访问抽象，不识别或直接引用 mobile/embed 后端。后端由构建或入口明确选择，不按 GOOS 或读取错误猜测。
- Go mobile 产品的 APK 资产读取与挂载：
  - **单一 EROFS 镜像只读挂载**：全部客体静态载荷（`opt/{audio,glibc,graphics,init,xta64}`）与运行期空挂载点（`run/{display,pulse,xdg}`）在构建期由 `//tools/erofs-packer`（基于 `github.com/erofs/go-erofs`）打包为确定性、无压缩、16 KiB 块大小（`blkszbits = 14`）的单一镜像 `assets/mnt.erofs`（ZIP `STORED`），POSIX 权限位、符号链接与空目录直接由 EROFS inode 表达，不生成 `.metadata`、不在 APK 内保留散装 `assets/mnt/` 目录树，也不解包到宿主目录。
  - **未修改上游 `fsimpl/erofs` 挂载**：Sentry 在 `boot.New` 调用 `Resources.OpenImageFD()` 获取偏移为 0 的镜像 FD，经未修改上游 gVisor `pkg/sentry/fsimpl/erofs` 构造只读断开挂载并挂入容器 `/mnt/asl/`（OCI 只读 bind 落在 `<dataDir>/assets/...` 时如 `--init` 直接从中派生子挂载）；`decorfs` 不承载 APK 资源挂载。
  - **单 FD 交付与回退**：`mnt.erofs` 由 Supervisor 缓存唯一原件 FD 至进程退出并经 AIDL 交付副本——AppFuse 可用且允许只读共享映射时保留偏移为 0 的代理 FD，否则复制到 cache 后立即 `unlink` 仅交出匿名 FD；映射能力在 Supervisor 判定，Go 侧不探测。
- 非 Go mobile 的程序与测试使用编译时 `go:embed mnt.erofs` 的同源 EROFS 镜像，写入匿名 memfd 交付 `OpenImageFD()`；不保留 `ROSETTA_X64LOADER_DIR`/`os.Open` 目录入口。standalone 的 embed 验证不能代替 APK assets API 验证。
- Introspection XML、文本配置等外部资源保持独立文件与单一资源源目录，不手工内联，不用环境变量或宿主目录 fallback。
- systrap 生成的执行代码保留上游形态，不纳入 Resources 改造。资源来源不随内存文件或角色重构改变；任何冲突立即报告并取得确认。

## 文件元数据

- 宿主文件由 Sentry 进程内的 decorfs 原生 VFS 实现；宿主 FD 保存真实内容、inode、mode、大小和时间，稀疏 owner、guest xattr 与 l2s 计数由 decorfs 存在与 `files/` 同级的 `filesystem/`（`AFS2`/`AFM2` 最终一致性布局，不写跨步待办事务日志，由启动 Quick Scrub 与定期/崩溃后全量 `Scrub` 校准修复并回收死槽）。没有独立 FileBackend、Gofer 文件进程、LISAFS 文件通道或树内可选后端回退。
- 容器 rootfs 与 overlay 镜像层使用 `Exclusive` VFS 缓存（正/负 dentry、元数据、dirents 与 xattr，借每桶 `attrEpoch` 检测跨挂载变更）；OCI bind 挂载使用 `Shared` 重验证模式。
- 虚拟所有权/xattr 以真实 dev/ino 关联，不含 container_id；跨容器 hardlink/bind/l2s 共享，容器启停和删除不清文件属性。原 inode 仍由名字、FD 或映射持有时属性继续有效；确认新 inode 创建时仅在存在旧槽或非默认 owner 时才取子桶 EX 重置。宿主绕过 decorfs 的删除重建保留同类限制；不为此增加 generation/btime 检验框架、标记、内核通知、轮询、逐 I/O 查询或进程 abort。

## 内存

- 动态 MemoryFile 直接使用普通 memfd，创建失败返回错误；没有普通文件降级、后端选择、探测或专用目录/锁/残留清理。
- 不删除上游 pgalloc 的通用能力，也不删除独立的 Android statx/membarrier/I/O 兼容。
- 内存以最后一个 FD/映射释放为准；不承诺只重启 Supervisor 就能全部回收。

## Go

- `runtime/core/sentry`（Go 模块）与 `runtime/core/android`（合并了 shim 绑定的 Android 壳）共同构成核心执行层；原生库（`libgojni.so`、`libshim.so`）、Java/Kotlin 绑定与拍平资产均由 Bazel 在同仓库依赖图中直接组装进 APK。`IExecutor` NDK Binder 客户端使用单一 `IExecutor.aidl` 经 `aidl_ndk_library`（`aidl --lang=ndk --min_sdk_version=29`）生成的 C++ `BpExecutor`，由薄 cgo C++ 桥接调用。内核与平台原生能力用 cgo 直接调用；不要在 Kotlin 或 Java 里重写一遍再回传给 Go。设备 API 级别缓存、Sentry 的 liblog 写入、进程显示名写入都属于这一类。
- 跨 gomobile 边界的阻塞/I/O/可取消调用统一采用 `runtime/core/sentry/pkg/hosted/goasync` 模板接口（`*Async(..., cb *Completion) goasync.CancelHandle`）并由 `tools/gobind-bazel` 自动生成 Kotlin 协程绑定（`GoAsync.kt`、`<Pkg>Async.kt`、`Suspend<Iface>.kt`）。遵守两条 gomobile 内存/映射铁律：① 所有 Java → Go 的 `[]byte` 入参（含 `*Async` 方法与 `BytesCompletion.Resolve`）均为 `modeTransient` 借用，跨返回边界传递前必须同步 `bytes.Clone`；② 跨 JNI 的 `CancelHandle` / `*Completion` 实现必须使用指针接收者以供 `seq.ToRefNum` 哈希索引。

## Kotlin

- `runtime/core/android` 的 Kotlin 部分负责各 Role 实现，全部在 `com.github.rosetta.sys.core` 包；通用进程架构层在 `framework/worker/runtime`（`com.github.rosetta.worker`）。原生交互优先使用满足功能要求的 Android SDK 公开 API。功能需要隐藏 API 时，优先使用相应的隐藏 API。需要直接调用原生接口时，使用已授权的 JNA。替换既有接入以实际问题或功能需求为依据。
- SupervisorService 与 WorkerService 继承 ComponentService，以 `lifecycleScope` 为生命周期根；WorkerManager 直接使用父 Scope 的 Job，不另建管理器 Job。确需独立关闭的子作用域必须显式挂到父 Job；同步 Binder 桥接不剥离父 Job。
- 管理链、DAO、事务、等待、跨进程协程 RPC（`framework/binder` 的 `@BinderService` + `BinderReplyRouter`）与反向 gobind 代理（实现生成的 `Suspend*` 接口并经 `toGobind(scope)` 交给 Go）统一使用挂起函数与协程 Mutex。所有产品 Binder 服务端禁止使用 `runBlocking`：阻塞/挂起/I/O 接口声明为 `@BinderService` 内的 `suspend fun`，由 KSP 生成的 `BinderRpcStub` 派发至 `scope`，纯内存瞬时热路径声明为普通同步函数直接由 `BinderRpcStub.dispatchSync` 统一映射异常；`runBlocking` 只用于不可避开的 Android 框架同步回调（如 `ContentProvider.openFile`、`SurfaceHolder.Callback.surfaceDestroyed`）与测试，不在挂起领域或反向 gobind 回调里使用。Binder 的 UID/PID 在进入协程前同步捕获。
- Parcelable 只用于 IPC，不把 Parcel 字节持久化；Worker 参数由 Factory 提供 KSerializer，用 kotlinx.serialization 存为 JSON。
