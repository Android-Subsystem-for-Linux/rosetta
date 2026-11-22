# Supervisor 管理链与身份

[文档目录](../README.md) · [角色与 Factory](roles.md) · [生命周期](lifecycle.md) · [术语表](../guide/glossary.md)

**Supervisor 是唯一 FGS，使用纯 Kotlin、协程和 Room 管理所有 Worker。RunscEdgeProvider 和以 AutoService 注册的 [Supervisor 插件](#supervisor-插件)位于同一 `:supervisor` 进程，只通过公开 AIDL 接入。**

FGS 是 Android 前台服务，Room 管理本地 SQLite，AIDL 定义 Binder 接口。Scope 是协程作用域，Job 表示其生命周期；这些对象各自属于一个 Android 进程。

```mermaid
flowchart TB
    Entry["UI / runsc"] --> Service["SupervisorService<br/>同步入口 / 就绪门"]
    Service --> C["SupervisorCoordinator<br/>容器与资源编排"]
    C --> WM["WorkerManager<br/>统一出生 / 绑定 / 认养 / 回收"]
    WM --> DB[("Room / supervisor.db")]
    WM --> WS["WorkerService"]
    C --> Session["每容器一个运行引用<br/>sentry + executor 集合"]
    Session --> Host["本容器 ISentryHost"]
    Host --> WM
```

| 对象 | 职责 |
|---|---|
| SupervisorService | FGS、公开 AIDL 和启动恢复后的就绪门 |
| SupervisorCoordinator | 容器状态、容量、退出回放、删除与统一池压力处理 |
| WorkerManager | 共同生命周期和组件池；持有各 Worker 的原管理连接；角色初始化通过类型明确的调用者动作注入 |
| 每容器运行引用 | 一个 sentry；executor 可有多个活跃、清理或空闲实例，使用集合 |
| SupervisorDatabase / WorkerDao | Supervisor 公共出生/参数快照与容器关系的原子预留、条件状态更新和 FK 删除 |
| RunscEdgeProvider | 框架的[CLI 接入组件](../ipc/runsc-grpc.md)；共享绑定、启动协商、必要重绑与会话，通过公开 AIDL 使用管理服务 |

WorkerManager/Service 通过 RoleFactoryRegistry 查询已缓存 Factory，创建一个带 Context 的 Role。框架不强制数据库接口，业务 Role 可按需要自行使用 DB，公共出生/快照由 Supervisor 的 WorkerStore 保存。新增角色不复制 manager、ServiceConnection、死亡等待或公共存储算法。Supervisor 自身不加载 Go 或执行端；插件按需加载自己的原生库。

```mermaid
flowchart TB
    Reserve["挂起短事务<br/>占组件 + 出生/角色行"] --> Bind["事务外 AMS 绑定"]
    Bind --> Init["事务外专属资源引导"]
    Init --> Commit["短事务条件提交 READY"]
    Bind --> Failure["失败 / 取消"]
    Init --> Failure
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
    S --> C["Coordinator 子 Job"]
    Edge["workers Provider 的进程生命周期 Scope"] --> Connection["公开 AIDL 绑定"]
    Edge --> Sessions["CLI 会话 → 命令 → stdio 子任务"]
```

每个 Worker 进程：

```mermaid
flowchart TB
    W["WorkerService.lifecycleScope"] --> R["Role 任务"]
    W --> Children["sentry 子绑定组 Job"]
    Children --> Bindings["ServiceBinding 子 Job"]
```

Coordinator、子绑定组与单条 ServiceBinding 需要独立关闭自己的工作，因此持有显式挂到父 Job 的子 Job；不建立游离根。不同 Android 进程通过原 Binder 管理生命周期，各自的协程树不能跨进程共享 Job。

Provider 与 Supervisor 同进程，但职责和作用域独立。Provider 会话、命令和 stdio 属于 workers 接入对象的进程生命周期树，不访问 Supervisor 的内部 Scope；进程死亡时不保证 finally 执行。绑定、取消与资源边界见[CLI 生命周期](../ipc/runsc-stream.md#作用域与-fd-所有权)。

ON_DESTROY 会取消 lifecycleScope。Service 在交给基类销毁前，以 UNDISPATCHED 进入有界清理段，再用 withContext(NonCancellable + Dispatchers.IO) 执行解绑、关闭和终结。

清理与错误处理都在块内完成，不依赖切回已取消父上下文之后的代码；主线程不运行原生/数据库关闭，也不通过 launch(NonCancellable) 建立脱离父树的任务。[Lifecycle scope](https://developer.android.com/reference/androidx/lifecycle/LifecycleOwnerKt)、[取消时清理](https://kotlinlang.org/api/kotlinx.coroutines/kotlinx-coroutines-core/kotlinx.coroutines/-non-cancellable/)

```mermaid
flowchart LR
    Binder["同步 Binder/gomobile 入口<br/>先捕获 UID/PID"] --> Bridge["runBlocking · 仅最外层"]
    Bridge --> Suspend["挂起管理函数 / Mutex"]
    Local["框架内部协程"] --> Suspend
    Suspend --> DAO["挂起 DAO"]
    DAO --> Tx["useWriterConnection<br/>Transactor.withTransaction"]
```

进入挂起领域后不再次 runBlocking；同步 Binder/gomobile 桥接保留所属 Scope 的父 Job，不删除 Job 后创建独立根。生命周期与死亡回调投递到所有者作用域。Room 使用 sqlite-framework 的 AndroidSQLiteDriver 和挂起写事务，不使用 runInTransaction。主线程只处理轻量 Service 生命周期，原生装载和资源引导在后台。

恢复方法只认养原实例，不调用新建的 initialize/attach；绑定与退役顺序见[生命周期](lifecycle.md#停止与删除)。跨角色依赖的停止由 Coordinator 编排。stub 高频借出/归还留在 sentry，查询 usage 按需取快照；统一 Worker 管理不把热路径变成 Binder 或 SQL 操作。

## Supervisor 插件

插件是调用方随 Supervisor 常驻的组件，用 `@AutoService(SupervisorPlugin::class)` 注册，框架不认识具体插件。它不占 Worker 组件，也不是 Role：容器的 Sentry 与 executor 才走 Worker 生命周期。

| 阶段 | 行为 |
|---|---|
| 启动 | 恢复完成、就绪门打开后，SupervisorService 用 ApkServiceLoader 加载全部插件，各自在后台调用 `start(context, ISupervisor)`；插件名重复时报错 |
| 查询 | `ISupervisor.plugin(name)` 等待该插件启动完成并返回它的 Binder；未知名字或启动失败时把错误交给调用方，不影响 Supervisor 与其他插件 |
| 调用 Supervisor | 插件只用启动时拿到的公开 `ISupervisor`，不访问 Coordinator、WorkerManager 或内部 Scope。同进程调用不经 Parcel：传给 `IContainer` 的 ParcelFileDescriptor 由 Supervisor 转交后关闭，调用方应传入可交出所有权的副本 |
| 关闭 | onDestroy 的有界清理段先取消未完成的启动、关闭已启动的插件，再关闭管理器；容器不因插件关闭而停止 |

插件运行在 FGS 进程里，它的崩溃会让 Supervisor 一起重启，存活的 Sentry 按[恢复流程](lifecycle.md)重新认养。

## 身份与业务引用

| 信息 | 来源与用途 |
|---|---|
| 角色、归属、出生配置 | Supervisor 事务创建；活进程不可重设 |
| 组件与 endpoint | WorkerManager 发起的实际绑定，不靠自注册 |
| instanceToken | WorkerService 进程出生时固定；辅助区分重建，不授予权限 |
| executor PID/TID/容量 | 原运行协商与诊断，不用于授权、认养或杀其他进程 |
| 组件释放 | 原实例 Binder 死亡和创建操作终态；不靠超时猜测 |
| executor 认养 | 存活 sentry 的原 WorkerRef、原 Binder 与固定 ownerSentryId |

WorkerId 表示一次 Android 进程出生，guest PID/task 属于 gVisor。固定描述与原 Binder 用于生命周期匹配，PID/UID/令牌不作为恶意同 UID 代码的安全凭证。

| 角色 | 正常业务交付的能力 |
|---|---|
| sentry | 本容器子实例申请/退出上报、子实例重要绑定；在同一 Sentry 进程以 decorfs 原生 VFS 执行文件操作 |
| executor | 一次执行资源、原 systrap、控制 D-Bus；执行线程附加过滤 |

executor 不接收 ISupervisor、ISentryHost 或 Registry，不自注册；停止只针对原出生实例，不依据它自报的 PID 操作其他进程。普通 UID 的权限共享与 seccomp 边界见[安全模型](../architecture/security.md)。
