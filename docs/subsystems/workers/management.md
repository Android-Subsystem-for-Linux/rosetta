# Supervisor 管理链与身份

[文档目录](../../README.md) · [角色与 Factory](roles.md) · [生命周期](lifecycle.md) · [术语表](../../guide/glossary.md)

**Supervisor 是唯一 FGS，只管理一棵 Worker 进程树：创建、停止、父进程死亡时级联回收、组件压力和常驻角色。它不认识容器、Docker 或 runsc。容器引擎是常驻角色 `engine`，runsc 的容器是命名的顶层 Sentry；它们都直接调用 Sentry 的 `ISentry`。**

FGS 是 Android 前台服务，Room 管理本地 SQLite，AIDL 定义 Binder 接口。Scope 是协程作用域，Job 表示其生命周期；这些对象各自属于一个 Android 进程。

```mermaid
flowchart TB
    Entry["App / DevToolsProvider / 测试"] -->|"ISupervisor"| Service["SupervisorService<br/>同步入口 / 就绪门"]
    Service --> Tree["WorkerTree<br/>父子关系 / 级联 / 命名 / 常驻角色"]
    Tree --> WM["WorkerManager<br/>出生 / 绑定 / 认养 / 死亡"]
    WM --> DB[("Room / supervisor.db")]
    WM --> WS["WorkerService"]
    WS -->|"IWorkerHost（每个 Worker 一个）"| Tree
```

| 对象 | 职责 |
|---|---|
| SupervisorService | FGS、公开 `ISupervisor` 和启动恢复后的就绪门 |
| WorkerTree | 进程树语义：`spawn`、`find`、`list`、`stop`；为每个 Worker 创建绑定到其 ID 的 `IWorkerHost`；子进程随父进程停止；命名顶层 Worker 的死亡记录；常驻角色的启动与退避重启；组件压力 |
| WorkerManager | 共同生命周期和组件池；持有各 Worker 的原管理连接，报告死亡 |
| SupervisorDatabase / WorkerStore | 出生记录、父子关系、名字与退出码的原子预留和条件状态更新 |
| DevToolsProvider / DevToolsRole | `devtools/android` 的 [CLI 接入层](../devtools/overview.md)：`DevToolsProvider` 独立运行在极薄 `:devtools` 进程，通过 `SupervisorConnector` 维护共享 `flags=0` 绑定并同步派发至按需顶层 Worker `DevToolsRole`（`devtools:worker`，运行在 `:workerN` 受 `SupervisorService` `BIND_IMPORTANT` 保活）；两者只用公开 `ISupervisor`、`IDevTools` 与 `ISentry` |

WorkerManager/Service 通过 RoleFactoryRegistry 查询已缓存 Factory，创建一个带 Context 的 Role。框架不强制数据库接口，业务 Role 可按需要自行使用 DB。新增角色不复制 manager、ServiceConnection、死亡等待或公共存储算法。`:supervisor` 不加载 Go 或执行端。

## 前台服务通知

SupervisorService 发布唯一的运行通知，其渠道名称、文案、单色小图标与强调色资源直接随 `framework/worker/runtime` 模块提供（`framework/worker/runtime/src/main/res/`，App 可按需经资源合并覆写），`app/src/main/AndroidManifest.xml` 不再声明 `SupervisorService` 或 `meta-data`：

| 资源 | 用途 |
|---|---|
| `notification_channel_name`、`notification_channel_description` | 通知分类名称与说明字符串 |
| `notification_title`、`notification_text`、`notification_expanded_text` | 标题、摘要和展开说明字符串 |
| `ic_notification_key` | 单色通知小图标 drawable |
| `notification_color` | 图标强调色 color |

CLI 启动和系统重建均使用同一资源配置；通知点击通过宿主包的 launcher 入口直接进入 Activity，使用 `NEW_TASK | SINGLE_TOP` 复用现有任务。通知权限获准后，App 复用前台服务启动入口重发同一通知 ID，不重建 Worker 或管理页面。用户侧行为见[运行容器](../../guide/running.md#1-构建与安装)。

## 接口

| 接口 | 调用方 | 方法 |
|---|---|---|
| `ISupervisor` | App、Provider、测试；创建顶层 Worker | `spawn(WorkerRequest)`、`find(name)`、`listWorkers()`、`stopWorker(id)` |
| `IWorkerHost` | 每个 Worker 一个，只能管理自己的子进程 | `spawn(WorkerRequest)`、`stop(child)`、`exited(code)`、`openAssetFd(name)` |
| `IWorker` | Supervisor 对每个 Worker | `connect()`、`attachHost(host)`、`children()`、`trim()`、`stop(id)` |

`WorkerRequest` 是角色 Key、角色参数与可选的名字；`spawn` 返回 `SpawnedWorker`，即子进程的 `WorkerRef` 与角色 endpoint，调用方按 Factory 适配为 `ISentry`、`IExecutor` 等专属接口。Supervisor 以 BIND_IMPORTANT 绑定每个 Worker，OOM 优先级随 FGS 传给整棵树；Sentry 另用 executor 的 `WorkerRef` 建立[重要绑定](lifecycle.md#启动)，用于共享页回收前的死亡确认。`find(name)` 返回 `NamedWorker`：记录、出生参数与 endpoint；进程已死时 endpoint 为空，记录里仍有退出码。

`IWorkerHost` 对象本身就是调用者身份：Supervisor 凭它所属的 Worker 确定父进程，不按 PID/UID 区分调用方。`openAssetFd` 交付 Supervisor 所持资源 FD 的副本：AppFuse 代理，或在 cache 中已 unlink 的副本，见[运行期资产](../kernel/assets-and-rootfs.md)。`exited` 记录角色报告的退出码，Sentry 在 init 退出时调用它，使 `runsc state` 在 Sentry 进程结束后仍能回答。

## 进程树

| 规则 | 内容 |
|---|---|
| 父子关系 | `workers.parent` 记录创建者。顶层 Worker 由 `ISupervisor.spawn` 创建；子进程由父进程的 `IWorkerHost.spawn` 创建，父进程不在世时拒绝 |
| 级联 | 停止一个 Worker 先停止它的全部后代；父进程死亡时 Supervisor 停止其后代。executor 与 display 不会比所属 Sentry 活得久，engine 的 Sentry 不会比 engine 活得久，对应 Linux 的 `PR_SET_PDEATHSIG` 与 cgroup 整体回收 |
| 名字 | 顶层 Worker 与子 Worker（如 `display:<containerId>`）均可命名，名字全局唯一；同名记录存在时 `spawn` 报错 |
| 死亡记录 | 命名的非常驻顶层 Worker 意外死亡后，记录保留为 DEAD 和退出码（未报告时记 137），直到 `stopWorker`，类似未被 wait 的进程。请求停止和未命名的 Worker 死亡后记录直接删除 |
| 常驻角色 | Factory 声明 `persistentArguments` 的角色由 Supervisor 保持一个以 RoleKey 命名的顶层实例。意外死亡后从 1 s 起翻倍退避重启，上限 60 s；存活满 60 s 后退避归位。当前有 `engine` 与可选的 `audio` |
| 组件压力 | 组件用尽时对所有 READY Worker 调用 `IWorker.trim()`，等待组件释放（20 s 内），再重试一次。Sentry 借此退役[空闲 executor](executor-pool.md)，`DevToolsRole` 在无活跃会话时自退役 |

### 调度组

Android 按进程状态把进程放进调度组（`/proc/<PID>/cpuset` 与 cpu cgroup）。服务进程从 BIND_IMPORTANT 的绑定方继承调度组，没有这个标志时最高只到 `foreground`。Supervisor 以 BIND_IMPORTANT 绑定 Worker，App 也以 BIND_IMPORTANT 绑定 Supervisor：界面在前台时 Supervisor 与全部 Worker 都在 `top-app`，界面退到后台后随前台服务回到 `foreground`。

调度组决定容器线程落在哪类核上。Qualcomm 的 WALT 调度器只对 `top-app` 开启 `cpu.uclamp.colocate`，`foreground` 组里 executor 与 Sentry 这类短时、频繁交接的线程几乎都留在小核。

## 管理器与事务

```mermaid
flowchart TB
    Reserve["挂起短事务<br/>核对父进程/名字，占组件 + 出生行"] --> Bind["事务外 AMS 绑定"]
    Bind --> Host["attachHost：交付 IWorkerHost"]
    Host --> Commit["短事务条件提交 READY"]
    Bind --> Failure["失败 / 取消"]
    Host --> Failure
    Failure --> Stop["回收原实例 / 确认死亡"]
    Stop --> Free["事务释放占用"]
```

管理器 Mutex 只保护短时内存状态和进行中操作，不包住 Binder、I/O、死亡等待或初始化。并发启动通过统一组件 UNIQUE 与进行中任务协调；一个 WorkerId 的停止操作只执行一次。数据库事务不获取管理器 Mutex，不等待角色回调。

WorkerManager 直接使用调用方传入的 Scope 和同一个 Job，不创建自己的根 Job 或 SupervisorJob。它记录每条连接的启动任务；close 只取消并等待这些任务、释放自身绑定，不取消或等待父 Job。取消与失败进入同一回收流程；未确认死亡保留 STOPPING/组件占用，不能靠 finally 假装成功。先阻止新申请，再关闭进行中任务和绑定，最后关闭数据库。

## Service 的协程树

SupervisorService 与 WorkerService 直接继承 ComponentService。ComponentService 持有 LifecycleRegistry，发送 ON_CREATE/ON_DESTROY；每个 Service 以自己的 lifecycleScope 为根。后台 Scope 只切换到 Dispatchers.IO，保留同一个 Job，Role 通过 WorkerEnvironment 继承它。

Supervisor 进程：

```mermaid
flowchart TB
    S["SupervisorService.lifecycleScope"] --> Startup["启动恢复"]
    S --> Manager["WorkerManager 连接任务"]
    Manager --> B["ServiceBinding 子 Job"]
    S --> T["WorkerTree 子 Job<br/>常驻角色的保持任务"]
```

每个 Worker 进程：

```mermaid
flowchart TB
    W["WorkerService.lifecycleScope"] --> R["Role 任务"]
    W --> Children["子绑定组 Job"]
    Children --> Bindings["ServiceBinding 子 Job"]
```

`:devtools` 进程：

```mermaid
flowchart TB
    Edge["DevToolsProvider 进程生命周期 Scope"] --> Connection["SupervisorConnector 共享绑定与 IDevTools 派发"]
```

WorkerTree、子绑定组与单条 ServiceBinding 需要独立关闭自己的工作，因此持有显式挂到父 Job 的子 Job；不建立游离根。不同 Android 进程通过原 Binder 管理生命周期，各自的协程树不能跨进程共享 Job。

`DevToolsProvider` 独立运行在极薄 `:devtools` 进程，返回 `AttachResult` 后不遗留后台协程，允许 Android 冻结或回收；所有活跃 CLI 会话作为 `DevToolsRole` 的子作用域运行在 `:workerN` 进程，由 `SupervisorService` 的 `BIND_IMPORTANT` 绑定保活，与 `:supervisor` 及 App 主进程均完全隔离，不访问 Supervisor 内部 Scope 也不唤起主进程；进程死亡时不保证 finally 执行。绑定、取消与资源边界见[DevTools 协议与作用域](../devtools/protocol.md#作用域fd-所有权与故障语义)。

ON_DESTROY 会取消 lifecycleScope。Service 在交给基类销毁前，以 UNDISPATCHED 进入有界清理段，再用 withContext(NonCancellable + Dispatchers.IO) 执行解绑、关闭和终结。

清理与错误处理都在块内完成，不依赖切回已取消父上下文之后的代码；主线程不运行原生/数据库关闭，也不通过 launch(NonCancellable) 建立脱离父树的任务。[Lifecycle scope](https://developer.android.com/reference/androidx/lifecycle/LifecycleOwnerKt)、[取消时清理](https://kotlinlang.org/api/kotlinx.coroutines/kotlinx-coroutines-core/kotlinx.coroutines/-non-cancellable/)

```mermaid
flowchart LR
    Binder["oneway Binder + AsyncReply<T><br/>先在 Binder 线程捕获 UID/PID"] --> Dispatch["派发至所属 Scope（Dispatchers.IO）<br/>零 runBlocking，微秒释放 Binder 线程"]
    Dispatch --> Suspend["挂起管理函数 / Mutex / goasync / Tokio UniFFI"]
    Local["框架内部协程"] --> Suspend
    Suspend --> DAO["挂起 DAO"]
    DAO --> Tx["useWriterConnection<br/>Transactor.withTransaction"]
```

阻塞、I/O、持锁或跨进程级联的 AIDL 方法统一通过 [`AsyncReply<T>`](../ipc/binder.md#协程异步交接asyncreplyt) 异步交接，不占用 Binder 线程也不嵌套 `runBlocking`；仅瞬时内存查询、事件订阅与热路径 `createThread`/`startThread` 走同步 `Role.syncBinder`。跨 Kotlin/Go 的阻塞调用通过 [`goasync`](../ipc/native-bindings.md#双向异步与协程契约) 双向协程化，跨 Kotlin/Rust 的 `audio`/`display` 走 Tokio 异步 UniFFI。Room 使用 `sqlite-framework` 的 `AndroidSQLiteDriver` 和挂起写事务，不使用 `runInTransaction`。主线程只处理轻量 Service 生命周期，原生装载和资源引导在后台。

恢复只认养原实例，不重复角色的首次初始化；顺序见[生命周期](lifecycle.md#认养存活实例)。stub 高频借出/归还留在 Sentry，查询 usage 按需取快照；Worker 管理不把热路径变成 Binder 或 SQL 操作。

## 身份与业务引用

| 信息 | 来源与用途 |
|---|---|
| 角色、父进程、名字、出生配置 | Supervisor 事务创建；活进程不可重设 |
| 组件与 endpoint | WorkerManager 发起的实际绑定，不靠自注册 |
| instanceToken | WorkerService 进程出生时固定；辅助区分重建，不授予权限 |
| executor PID/TID/容量 | Sentry 内的运行协商与诊断，不用于授权、认养或杀其他进程 |
| 组件释放 | 原实例 Binder 死亡和创建操作终态；不靠超时猜测 |
| 子进程认养 | 父进程经 `IWorker.children()` 列出的原 WorkerRef、原 Binder 与记录中的父进程 |

WorkerId 表示一次 Android 进程出生，guest PID/task 属于 gVisor。固定描述与原 Binder 用于生命周期匹配，PID/UID/令牌不作为恶意同 UID 代码的安全凭证。

| 角色 | 父进程 | 保活与业务能力 |
|---|---|---|
| `engine` | 无（常驻、名为 `engine`） | `retainSelf=true`；dockerd 与 embedded containerd；经 `IWorkerHost.spawn` 为每个 task 创建 Sentry |
| `audio` | 无（可选常驻、名为 `audio`） | `retainSelf=true`；全局嵌入式 PulseAudio 17.0 + Oboe AAudio Fast Track 输出与单协程 AudioFocus 管理，见[音频子系统](../media/audio.md) |
| `devtools` | 无（按需、名为 `devtools:worker`） | `retainSelf=false`；承载活跃 `devtools runsc` gRPC 会话与 stdio 管道；经公开 `ISupervisor`/`ISentry` 操作容器，空闲响应 `trim` 自退役 |
| `sentry` | `engine`，或无（runsc 容器，名为容器 ID） | `retainSelf=true`；容器 Kernel；经 `IWorkerHost.spawn` 创建 `executor` 与按需子 Worker `display:<containerId>`；同进程以 decorfs 执行文件操作 |
| `display` | `sentry`（具名子 Worker `display:<containerId>`） | `retainSelf=true`；单容器原生 Wayland Server、Kumquat GPU、`VideoServer` 硬件解码与 `AChoreographer` VSYNC 呈现，见[显示与图形架构](../media/architecture.md) |
| `executor` | `sentry` | `retainSelf=false`；一次执行资源、原 systrap、控制 D-Bus 与 DBT 执行线程（含轻量 seccomp 过滤） |

executor 不调用 `IWorkerHost`，不接收 `ISupervisor` 或 Registry，不自注册；停止只针对原出生实例，不依据它自报的 PID 操作其他进程。普通 UID 的权限共享与 seccomp 边界见[安全模型](../../architecture/security.md)。
