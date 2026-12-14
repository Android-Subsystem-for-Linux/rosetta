# Worker 进程树与角色架构

[文档目录](../../README.md) · [生命周期与复用](lifecycle.md) · [Binder 协议](../ipc/binder.md) · [模块与 KSP](../../architecture/modules.md#ksp-的职责) · [术语表](../../guide/glossary.md)

**Rosetta 采用两层进程架构：`SupervisorService` 是 `:supervisor` 进程中的唯一前台服务（FGS），只管理一棵通用 Worker 进程树，不认识容器、Docker 或 runsc；每个 Worker 进程通过 SPI 注册的 `RoleFactory` 承载一个固定业务角色（`engine`、`sentry`、`executor` 及可选的 `audio`、`display`），父子关系与生命周期由框架统一托管。**

```mermaid
flowchart TB
    Entry["App / DevToolsProvider / 测试"] -->|"Supervisor"| Service["SupervisorService（唯一 FGS）<br/>同步入口 / 就绪门"]
    Service --> Tree["WorkerTree<br/>父子关系 · 级联 · 命名 · 常驻角色"]
    Tree --> WM["WorkerManager<br/>出生 · 绑定 · 认养 · 死亡"]
    WM --> DB[("Room / supervisor.db")]
    WM --> WS["WorkerService（512 个 KSP 槽位）"]
    WS -->|"WorkerHost（每 Worker 独立身份）"| Tree
    WS --> Reg["RoleFactoryRegistry<br/>SPI 只读映射"]
    Reg --> Role["固定 Role 实例<br/>engine · audio · sentry · display · executor"]
```

---

## 管理链与职责边界

| 组件 | 所在模块与职责 |
|---|---|
| `SupervisorService` | `framework/worker/runtime`；唯一 FGS，公开 `Supervisor` 与启动恢复后的就绪门；`:supervisor` 不加载 Go 或 Rust 执行端 |
| `WorkerTree` | 进程树语义：`spawn`、`find`、`list`、`stop`；为每个 Worker 签发绑定到其 `WorkerId` 的 `WorkerHost`；父死级联停后代；维护命名顶层 Worker 死亡记录、常驻角色退避重启与组件压力回收 |
| `WorkerManager` | 共同生命周期与组件池；持有各 Worker 的原管理连接，上报 Binder 死亡 |
| `SupervisorDatabase` / `WorkerStore` | Room + `AndroidSQLiteDriver` 挂起事务，持久化出生记录、父子关系、唯一名字与退出码 |
| `WorkerService` | `@RosettaProcess(count = 512, name = "worker")` 的公共基类，处理出生冻结、角色创建、`retainSelf` 保活与自终止 |
| `RoleFactoryRegistry` | Hilt `WorkerModule` 以 `@Singleton` 注入：经 `ApkServiceLoader` 读取 SPI，每进程构建一次 `RoleKey → RoleFactory` 只读映射 |
| `DevToolsProvider` | `devtools/android` 的 [CLI 接入层](../devtools/overview.md)；驻留 `:supervisor` 进程复用唯一 FGS 生命周期以避开 Android 14+ Cached App Freezer，代码与作用域与 Supervisor 严格隔离，仅经公开 `Supervisor`/`SentryControl` 操作容器 |

### 前台服务通知

`SupervisorService` 发布唯一运行通知，资源直接随 `framework/worker/runtime/src/main/res/` 提供（App 可按需经资源合并覆写），`app/src/main/AndroidManifest.xml` 不再声明 `SupervisorService` 或 `meta-data`：

- 渠道与文案：`notification_channel_name`、`notification_channel_description`、`notification_title`、`notification_text`、`notification_expanded_text`
- 图标与强调色：`ic_notification_key`、`notification_color`

CLI 启动与系统重建共用同一配置；点击通知经宿主 launcher 入口以 `NEW_TASK | SINGLE_TOP` 回到现有任务。通知权限获准后复用前台服务入口重发同一通知 ID，不重建 Worker。用户侧说明见[运行容器](../../guide/running.md#1-环境与安装)。

---

## 角色注册（`RoleFactory` 与 `Role`）

每个角色在同类内部提供公开无参的 `Factory`，标注 `@AutoService(RoleFactory::class)`（带 `@SuppressWarnings("rawtypes")` 明确 SPI 泛型擦除边界，由 `auto-service-ksp` 生成 `META-INF/services/`）。框架不维护中央角色枚举、创建 `when` 分支或 `Class.forName` 字符串反射。

```kotlin
interface RoleFactory<Arguments : Parcelable, Endpoint : IInterface> {
    val key: RoleKey
    val argumentsType: Class<Arguments>
    val argumentsSerializer: KSerializer<Arguments>
    val persistentArguments: Arguments? get() = null
    fun create(arguments: Arguments, environment: WorkerEnvironment): Role<Arguments, Endpoint>
    fun asInterface(binder: IBinder): Endpoint
}

abstract class Role<Arguments : Parcelable, Endpoint : IInterface>(
    protected val arguments: Arguments,
    protected val environment: WorkerEnvironment,
) {
    protected val context: Context get() = environment.context
    protected val applicationContext: Context get() = context.applicationContext
    protected val scope: CoroutineScope get() = environment.scope

    abstract val endpoint: Endpoint
    open val retainSelf: Boolean get() = false
    open suspend fun bound() {}
    open suspend fun attachHost(host: WorkerHost) {}
    open suspend fun children(): List<WorkerRef> = emptyList()
    open suspend fun trim() {}
    abstract suspend fun close()
}
```

| 成员 | 调用时机与语义 | 默认 |
|---|---|---|
| `persistentArguments` | 非空时由 Supervisor 保持一个以 `RoleKey` 命名的顶层实例并按退避重启 | `null` |
| `retainSelf` | 创建后、`bound()` 前由 `WorkerService` 建立自身保活绑定，持续至 `Role.close()` 完成 | `false` |
| `attachHost` | 创建后 READY 前，以及 Supervisor 重启认养时再次调用，交付新 `WorkerHost` | 不保存 |
| `children` | Supervisor 认养时返回本 Worker 自行绑定的子进程 `WorkerRef` | 空列表 |
| `trim` | 512 个组件槽位耗尽时释放可重建子进程（Sentry 据此退役空闲 executor） | 空实现 |

### 角色清单与参数边界

| 角色 | 父进程 | 保活 | 出生参数 | 资源引导与业务能力 |
|---|---|---|---|---|
| `engine` | 无（常驻，名 `engine`） | `retainSelf=true` | `EngineRole.Arguments`（空对象） | 首次 `attachHost` 启动 `dockerd` + embedded `containerd`；经 `WorkerHost.spawn` 为每个 task 创建 `sentry` |
| `audio`（可选） | 无（常驻，名 `audio`） | `retainSelf=true` | `AudioRole.Arguments`（空对象） | `bound` 启动全局嵌入式 PulseAudio 17.0 + Oboe 输出与单协程焦点机，见[音频子系统](../media/audio.md) |
| `sentry` | `engine`，或无（runsc 容器，名容器 ID） | `retainSelf=true` | `SentryRole.Arguments`（`containerId`、`specJson`、`rootfs`、可选 `bundlePath`） | `SentryControl.initialize` 启动 Go Kernel 与同进程 decorfs；经 `WorkerHost.spawn` 派生 `executor` 与按需子 Worker `display:<containerId>` |
| `display`（可选） | `sentry`（具名子 Worker `display:<containerId>`） | `retainSelf=true` | `StringArgument`（JSON `LaunchConfig`：`containerId`、可选 `vulkanDriverPath`） | `bound` 启动原生 Wayland Server、Kumquat GPU、`VideoServer` 硬解与 `AChoreographer` VSYNC 呈现，见[显示与图形架构](../media/architecture.md) |
| `executor` | `sentry` | `retainSelf=false` | `ExecutorRole.Arguments`（`nativeThreads`） | 构造 NDK Binder `IExecutor`；由父 Sentry 经 `attach` 交付 `ExecutorBootstrap` 与共享/控制/信号 FD，不调用 `WorkerHost` |

出生参数只包含不可变值对象，不携带 FD、Binder 或原生堆指针；资源在专用引导方法交付。`WorkerStore` 使用各 `RoleFactory.argumentsSerializer` 将出生参数持久化为 JSON（`Parcelable` 仅用于 IPC），schema 与 `BOOT_COUNT` 见[存储布局与数据库](../../architecture/storage-layout.md#supervisordb事务与-worker-出生记录)。

每个活 Worker 只固定绑定一个 `Role`，同组件的后续绑定返回原 `WorkerControl`/`Role` 引用，不同出生参数不能重设活实例。`RoleFactoryRegistry` 仅缓存无状态 `Factory`（不预启动任何角色）；在单一 APK 与默认 ClassLoader 下，`ApkServiceLoader` 优先经 `AssetManager.openNonAsset` 流式读取 `META-INF/services/` 并先解析全部构造器再实例化，split APK、自定义 ClassLoader 或读取异常时自动回退系统 `ServiceLoader`。release 混淆规则只保留 `RoleFactory` 提供者及其无参构造器。

---

## 进程树

| 规则 | 契约 |
|---|---|
| 父子关系 | `workers.parent` 记录创建者。顶层 Worker 由 `Supervisor.spawn` 创建；子 Worker 由父进程的 `WorkerHost.spawn` 创建（父进程不在世时拒绝），`WorkerHost` 对象本身即调用者身份 |
| 级联回收 | 停止任意 Worker 前先递归停止其全部后代；父进程意外死亡时 Supervisor 停止其后代。`executor` 与 `display` 不超过所属 `sentry`，`engine` 的 `sentry` 不超过 `engine` |
| 全局唯一名 | 顶层 Worker 与子 Worker（如 `display:<containerId>`）均可命名，名字全局唯一；同名记录存在时 `spawn` 报错 |
| 死亡记录 | 命名的非常驻顶层 Worker 意外死亡后，记录保留为 `DEAD` 与退出码（未经 `exited` 报告时记 `137`），直至 `stopWorker` 删除；主动停止或未命名 Worker 死亡直接删记录 |
| 常驻角色 | 声明 `persistentArguments` 的角色（当前为 `engine` 与可选 `audio`）意外死亡后从 `1 s` 起翻倍退避重启，上限 `60 s`；连续存活满 `60 s` 后退避重置 |
| 组件压力 | 512 个槽位耗尽时并发调用所有 `READY` Worker 的 `WorkerControl.trim()`，等待槽位释放（上限 `20 s`）后重试一次申请；不终止活跃 guest |

### 管理接口速览

| 接口 | 调用方 → 接收方 | 核心方法（详见 [Binder 协议](../ipc/binder.md)） |
|---|---|---|
| `Supervisor` | App / DevToolsProvider / 测试 → Supervisor | `spawn`、`find`、`listWorkers`、`stopWorker` |
| `WorkerHost` | Worker → Supervisor（每 Worker 独立对象） | `spawn`、`stop`、`exited`、`openAssetFd` |
| `WorkerControl` | Supervisor → `WorkerService` | `connect`、`attachHost`、`children`、`trim`、`@Oneway stop(expectedId)` |

### 调度组

Android 按进程状态将进程放入 `/proc/<PID>/cpuset` 与 cpu cgroup。服务进程从 `BIND_IMPORTANT` 绑定方继承调度组，无此标志时最高仅到 `foreground`。Supervisor 以 `BIND_IMPORTANT` 绑定所有 Worker，App 也以 `BIND_IMPORTANT` 绑定 Supervisor：前台时整棵树进入 `top-app`，退到后台后随 FGS 回到 `foreground`。在高通 WALT 调度器上，只有 `top-app` 开启 `cpu.uclamp.colocate`，`foreground` 组内短时高频交接的 `sentry` 与 `executor` 线程大多会被限制在小核。

---

## Linux 进程显示名

各角色在独立进程内按需写入 `/proc/self/task/<pid>/comm` 与原 `argv` 字节区（由 `/proc/self/stat` 的 `arg_start`/`arg_end` 定位，保留非 UTF-8 字节，无需 root）：

- `engine` 在 `Start` 中设为 `dockerd`，`sentry` 在 `Boot` 中设为 `runsc-sandbox`（均在 Go 入口直接设置，不经 Kotlin）。
- `executor` 空闲时由所属 Sentry 发布 `swapper`，承载 guest 后经 NDK Binder [`IExecutor.setProcessName`](../ipc/executor-channel.md#setprocessname) 同步代表 ThreadGroup 的 `comm`。
- 改名失败只记日志；显示名不是进程身份，Manifest `workerN`、AMS `processName`、`WorkerId`、`RoleKey`、DB `name`、原 Binder 与死亡确认均不受影响。App 与 Supervisor 名称不变。

---

## 事务边界与 Service 协程树

```mermaid
flowchart TB
    Reserve["挂起短事务<br/>核对父进程/名字，占组件 + 出生行"] --> Bind["事务外 AMS 绑定"]
    Bind --> Host["attachHost：交付 WorkerHost"]
    Host --> Commit["短事务条件提交 READY"]
    Bind & Host --> Fail["失败 / 取消"]
    Fail --> Stop["回收原实例 / 确认死亡"]
    Stop --> Free["事务释放占用"]
```

- **短锁原则**：管理器协程 `Mutex` 只保护短时内存状态与进行中任务，绝不包住 Binder、I/O、死亡等待或角色初始化；数据库挂起事务不获取管理器锁。
- **结构化并发**：`SupervisorService` 与 `WorkerService` 继承 `ComponentService`，以各自 `lifecycleScope` 为根（后台工作切换到 `Dispatchers.IO` 并沿用同一父 `Job`）。`WorkerManager` 直接复用父 Scope 与 `Job`；需要独立关闭的 `WorkerTree`、子绑定组与单条 `ServiceBinding` 持显式挂在父 `Job` 下的子 `Job`，不建游离根。
- **销毁清理**：`ON_DESTROY` 取消 `lifecycleScope` 前，Service 以 `CoroutineStart.UNDISPATCHED` 进入有界清理段，并在 `withContext(NonCancellable + Dispatchers.IO)` 内完成解绑、角色关闭与终结，不阻塞主线程。

```mermaid
flowchart LR
    subgraph SupProc[":supervisor 进程"]
        S["SupervisorService.lifecycleScope"] --> Startup["启动恢复"]
        S --> Manager["WorkerManager 连接任务"] --> B1["ServiceBinding 子 Job"]
        S --> T["WorkerTree 子 Job（常驻角色）"]
        Edge["DevToolsProvider 独立 Scope"] --> Conn["SupervisorConnector"]
        Edge --> Sess["每 CLI 会话 SupervisorJob"]
    end
    subgraph WorkerProc["各 Worker 进程"]
        W["WorkerService.lifecycleScope"] --> R["Role 任务"]
        W --> Ch["子绑定组 Job"] --> B2["ServiceBinding 子 Job"]
    end
```

- **异步与同步分流**：阻塞、I/O、持锁或跨进程级联的接口统一通过 [`framework/binder`](../ipc/binder.md#协程异步-binder-rpcframeworkbinder) 声明为 `@BinderService` 的 `suspend fun`，由 KSP 生成的 `BinderRpcStub` 派发至业务 `scope`（零 `runBlocking`，微秒级释放 Binder 线程，客户端单例 `BinderReplyRouter` 维持 O(1) `BinderProxy`）；仅瞬时内存查询、监听订阅与非阻塞流建链使用同步函数（`IExecutor` 的 `attach`/`createThread`/`startThread` 由 Sentry Go 与 Executor Rust 经 NDK Binder 直连，不经 Kotlin）。Room 采用 `sqlite-framework` 的 `AndroidSQLiteDriver` 与挂起写事务。

---

## 身份核对边界

| 维度 | 权威来源与边界 |
|---|---|
| 角色、父进程、名字、出生配置 | Supervisor 事务创建；活进程不可重设 |
| 组件与 endpoint | `WorkerManager` 发起的实际绑定，不接受自注册 |
| `instanceToken` | `WorkerService` 出生时生成；辅助区分重建，不作为安全凭证 |
| `executor` PID/TID/容量 | 仅用于 Sentry 内部协商与诊断，不用于授权、认养或跨进程查杀 |
| 组件释放 | 必须等待原 `WorkerControl` Binder 死亡或创建终态，不靠超时猜测 |

`WorkerId` 标识一次 Android 进程出生，与 gVisor 的 guest PID 相互独立。普通应用 UID 的权限共享与 seccomp 边界见[安全模型](../../architecture/security.md)。
