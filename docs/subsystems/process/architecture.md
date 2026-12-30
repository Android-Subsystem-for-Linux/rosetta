# Supervisor / Employee 进程树与服务架构

[文档目录](../../README.md) · [生命周期与复用](lifecycle.md) · [Binder 协议](../ipc/binder.md) · [总体架构](../../architecture/overview.md) · [存储布局](../../architecture/storage-layout.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/process/` · `framework/foundation/kotlin/` · `framework/container/kotlin/` · `contracts/parcel/process/` · `runtime/sentry/kotlin/` · `runtime/executor/kotlin/`

Android 不允许普通应用直接靠 `fork` 派生独立受管服务进程，后台进程又随时可能被系统冻结或回收。为此，**ASL 采用两层通用进程架构：`:supervisor` 进程里的 `SupervisorService` 是全应用唯一的前台服务（FGS，Foreground Service），只负责管理通用的 Employee 进程树和动态 FGS 租约，完全不感知容器、Docker 或 `runsc`。** 真正运行各类业务的每个 Employee 进程，都只承载一个继承自 `EmployeeService` 的业务 `Service` 子类，通过 `SplitComponentFactory` 从 512 个虚拟槽位中分配进程槽，再配合 Hilt 注入完成一次性出生绑定。10 类 `EmployeeType` 的具体业务分工与分包归属见[总体架构](../../architecture/overview.md)。

```mermaid
flowchart TB
    Entry["App · DevToolsProvider · 测试"] -->|"Supervisor (BIND_INCLUDE_CAPABILITIES)"| Service["SupervisorService（:supervisor 唯一 FGS）"]
    Service --> Tree["EmployeeTree：父子关系 · 级联停止 · 常驻与单例"]
    Tree --> EM["EmployeeManager：512 虚拟槽位 · 出生与死亡管理"]
    EM --> DB[("Room supervisor.db")]
    EM -->|"原子写入出生信息"| Handoff["no_backup/employee-slots/{slot}"]
    EM -->|"BIND_INCLUDE_CAPABILITIES"| SCF["SplitComponentFactory · EmployeeServiceOverride"]
    Handoff -.->|"instantiateService 读取"| SCF
    SCF -->|"零参构造 + EmployeeBirthStore"| ES["具体 EmployeeService 子类（10 类 EmployeeType）"]
    ES -->|"EmployeeHost（独立身份 + FGS 租约）"| Tree
```

---

## 管理链与职责边界

从外部调用方请求拉起一个进程，到目标进程里真正构造出对应业务 `Service`，中间按职责划分为以下组件：

| 组件 | 模块与职责 |
|---|---|
| `SupervisorService` | 位于 `framework/process/runtime`；全应用唯一 FGS，对外暴露 `Supervisor` 接口与启动恢复就绪门，注入 `StartupEngine`、`EmployeeFactoryRegistry` 与 `EmployeeSlotHandoff`；`:supervisor` 进程自身不加载 Go 内核或 Rust 执行端的原生库 |
| `EmployeeTree` | 维护进程树语义（`spawn`/`find`/`listEmployees`/`stopEmployee`），负责父死级联回收、命名死亡记录、常驻 Employee 退避重启与槽位压力回收，并为每个 Employee 签发专属 `EmployeeHost` |
| `EmployeeManager` | 维护通用生命周期与 512 个虚拟槽位池；在调用 `bindService` 之前通过 `EmployeeSlotHandoff` 原子写入出生交接文件，确认进程死亡后先删除交接文件再释放槽位 |
| `SupervisorDatabase` / `EmployeeStore` | 位于 `framework/process/runtime`；用 Room 持久化出生记录、父子关系、全局唯一名、退出码与槽位游标（Room / SQLite 引擎、事务边界与 `BOOT_COUNT` 契约见[存储布局](../../architecture/storage-layout.md)） |
| `EmployeeServiceOverride` | 标注 `@AutoService(ServiceOverride::class)`；在 `SplitComponentFactory.instantiateService` 中拦截 `EmployeeSlot0..511`，一次性认领 `EmployeeBirthStore` 并调用零参 `EmployeeFactory.createService()`；若遇缺包、交接文件损坏或重复出生，则返回 `RejectedEmployeeService` 自行终止，避免异常进程占坑 |
| `EmployeeService` / `ManagedSessionService` | 位于 `framework/process/api` 的公共基类（要求零参构造）；在 `onCreate()` 中通过 Hilt 注入 `EmployeeBirth` 与 `EmployeeFactoryRegistry`，默认 `createEndpointBinder()` 返回空令牌 `Binder()`，统一托管 `retainSelf` 自身保活、空闲回收、自终止与幂等死亡观察 |
| `ProcessHiltModule` | 标注 `@InstallIn(SingletonComponent::class)`，统一提供 `@Singleton` 的 `EmployeeFactoryRegistry`、`EmployeeSlotHandoff`、`EmployeeBirthStore` 与 `EmployeeBirth` |
| `DevToolsProvider` | 位于 `devtools/kotlin`（[DevTools 概览](../devtools/overview.md)）；驻留在 `:supervisor` 中复用唯一 FGS 以避开 Android Cached App Freezer，只通过公开的 `Supervisor` 与 `SentryControl` 接口协作 |

### 前台服务通知与插件化动态 FGS 租约

Android 要求在后台使用麦克风、摄像头或 USB 外设时，前台服务必须声明对应的 FGS 类型；但通用进程框架本身不能写死硬件权限，也不能强绑定可选动态分包。为此，`SupervisorService` 默认只在 `framework/process/runtime` 中提供基础通知资源（渠道文案 `notification_*`、图标 `ic_notification_key` 与强调色 `notification_color`，App 可通过资源合并覆写），并在框架自身清单里仅声明 `FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_SPECIAL_USE` 与 `foregroundServiceType="specialUse"`，不含任何硬件业务权限，再通过三步动态拼装：

- **构建期聚合**：各硬件模块在各自清单里声明所需的 FGS 类型与权限（例如音频声明 `microphone` + `RECORD_AUDIO`，摄像头声明 `camera` + `CAMERA`，USB 直通声明 `connectedDevice` + `FOREGROUND_SERVICE_CONNECTED_DEVICE`）。构建期这些声明会自动聚合到 `base` 清单，而不引入扩展模块的代码；哪怕可选 Split 独立分发，`SupervisorService` 依然保留完整声明。
- **运行期自省与仲裁**：`SupervisorService` 启动时调用 `PackageManager.getServiceInfo(...).foregroundServiceType` 读取最终合并后的掩码，交给 `SupervisorFgsController` 统一仲裁。业务服务需要后台硬件能力时，调用 `EmployeeService.acquireForegroundService(typeMask, onRevoked): ForegroundLease?` 租借对应的 `ServiceInfo.FOREGROUND_SERVICE_TYPE_*` 位掩码。控制器会原子合并所有并发租约，并监听调用方 Binder 死亡以便自动回收；租约释放后保留 `5 s` 降级宽限期，若系统抛出 `SecurityException` 或 `ForegroundServiceStartNotAllowedException`，则回滚并拒绝本次租借。
- **认养重放与双跳能力继承**：Supervisor 重启认养并触发 `onHostAttached` 时，框架会自动重放该 Employee 持有的活跃租约（若系统拒绝则回调 `onRevoked`）。同时，`:main -> :supervisor`（`SupervisorClient`）与 `:supervisor -> :employeeN`（`EmployeeManager`）两段绑定都携带 `Context.BIND_INCLUDE_CAPABILITIES`，把前台与 FGS 获得的麦克风、摄像头后台访问能力一路透传给业务 Employee。

CLI 启动与系统重建共用同一份通知配置。点击通知会以 `NEW_TASK | SINGLE_TOP` 回到宿主 launcher 任务；拿到通知权限后，框架复用同一个通知 ID 重发通知，不会重建 Employee（用户侧操作见[运行指南](../../guide/running.md)）。

---

## 服务注册（`EmployeeFactory` 与 `EmployeeService`）

新增一类 `EmployeeType` 时，不需要维护中央类型枚举、写反射分发，也不用复制粘贴 512 个空壳 `Service` 子类：每个业务服务只需继承零参构造的 `EmployeeService<Arguments>` 或 `ManagedSessionService`，并在同类内部提供一个标注 `@AutoService(EmployeeFactory::class)` 的无参 `Factory` 即可；如果业务服务还需要自己的 Hilt 依赖，再单独加上 `@AndroidEntryPoint`。

```kotlin
sealed interface EmployeeLaunchPolicy<out Arguments : Parcelable> {
    data object OnDemand : EmployeeLaunchPolicy<Nothing>
    data class Persistent<Arguments : Parcelable>(val arguments: Arguments) : EmployeeLaunchPolicy<Arguments>
    data class SharedSingleton<Arguments : Parcelable>(
        val arguments: Arguments,
        val idleTimeout: Duration? = null,
    ) : EmployeeLaunchPolicy<Arguments>
}
```

需要暴露自定义控制面 Binder 的服务覆写 `createEndpointBinder()`，调用方通过 KSP2 生成的 `<Interface>Binder.asClient(binder)` 访问；只通过 Unix 套接字通信的服务（`audio`、`camera`、`codec`、`tpm`）直接沿用默认的空令牌 `Binder()`，不需要写 `@BinderService` 样板代码。

| `EmployeeService` / `EmployeeFactory` 成员 | 调用时机与语义 | 默认 |
|---|---|---|
| `launchPolicy` | 启动策略：`OnDemand`（按需多实例）、`Persistent`（常驻并在崩溃后退避重启）或 `SharedSingleton`（按需单实例，支持 `idleTimeout` 与压力回收） | `OnDemand` |
| `retainSelf` | 在 `createEndpointBinder()` 之后、`onStartEmployee()` 之前建立自身保活绑定，一直维持到 `onClose()` 完成 | `false` |
| `isIdle` | 驱动 `SharedSingleton` 的 `idleTimeout` 自动退出与 `trim()` 回收；状态变化时需调用 `notifyIdleStateChanged()` | `false` |
| `createEndpointBinder` | `connect()` 首次启动时构造对外暴露的业务 endpoint `IBinder` | `Binder()` |
| `onStartEmployee` | `createEndpointBinder()` 与 `retainSelf` 完成后执行一次性业务初始化 | 空实现 |
| `onHostAttached` | 进程创建后进入 `READY` 之前，以及 Supervisor 重启认养时，交付新的 `EmployeeHost` | 空实现 |
| `collectChildren` | Supervisor 认养时返回当前 Employee 绑定的子进程 `EmployeeRef` 列表 | 空列表 |
| `onTrim` | 512 槽位耗尽时被调用，用于释放可重建资源或退出空闲单例（Sentry 会借此退役空闲 `executor`） | 空实现 |

### 服务清单与参数边界

下表列出全部 10 类已注册 `EmployeeType` 在框架层的启动契约（完整业务职责与动态分包映射见[总体架构](../../architecture/overview.md)）：

| `EmployeeType` | 启动策略与父进程 | `retainSelf` | 不可变出生参数（`Parcelable`） | Endpoint Binder |
|---|---|---|---|---|
| `engine` | `Persistent`，无父进程，固定名 `engine` | `true` | `EmptyArgument`（`contracts/parcel/process`） | `EngineControl` |
| `audio` | `SharedSingleton(idleTimeout=null)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | 默认空令牌 `Binder()` |
| `bluetooth` | `SharedSingleton(idleTimeout=60s)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | `BluetoothControl` |
| `codec` | `SharedSingleton(idleTimeout=60s)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | 默认空令牌 `Binder()` |
| `camera` | `SharedSingleton(idleTimeout=60s)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | 默认空令牌 `Binder()` |
| `inference` | `SharedSingleton(idleTimeout=null)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | `InferenceControl` |
| `sentry` | `OnDemand`，父进程 `engine` 或无 | `true` | `SentryArguments`（`contracts/parcel/hosted`：`containerId`/`specJson`/`rootfs`/可选 `bundlePath`） | `SentryControl` |
| `graphics` | `OnDemand`，`sentry` 子进程 `graphics:{id}` | `true` | `GraphicsArguments`（`runtime/graphics/kotlin/server`：`containerId`/可选 `vulkanDriverSpec`） | `GraphicsControl` |
| `tpm` | `OnDemand`，`sentry` 子进程 `tpm:{id}` | `true` | `TpmArguments`（`runtime/tpm/kotlin`：`containerId`/可选 `slotName`） | 默认空令牌 `Binder()` |
| `executor` | `OnDemand`，`sentry` 子进程 | `false` | `ExecutorArguments`（`contracts/parcel/hosted`：`nativeThreads`） | `IExecutor`（NDK Binder） |

出生参数只能包含不可变值对象，禁止携带 FD、Binder 或原生堆指针；这类资源一律在专用引导方法中交付。`EmployeeStore` 使用 `EmployeeFactory.argumentsSerializer` 把出生参数持久化为 JSON，`Parcelable` 只用于跨进程 IPC 传输。

### 单次出生绑定与双路 SPI 发现

为了保证每个 Employee 进程的身份一生不变，同时支持动态安装或卸载可选功能分包（Split），框架定义了以下注册与服务发现（SPI）规则：

| 机制 | 契约 |
|---|---|
| 1:1 不可变出生绑定 | 每个活着的 Employee 进程通过 `EmployeeBirthStore.claimOnce` 终生只绑定一个 `EmployeeService`。同组件重复绑定时会比对 `asl.employee.id`：一致就返回活实例，不一致则返回 `null` 绑定；二次实例化或遇到交接缺失、损坏、缺包时，由 `RejectedEmployeeService` 自杀。恢复前 `EmployeeTree.recover()` 会先调 `purgeUnknownTypes()` 与 `pruneSlotHandoffs()` 清掉已卸载 Split 的残留记录 |
| 双路 SPI 扫描（`ApkServiceLoader`） | 在 `isolatedSplits="false"` 下同时合并 `META-INF/services/{fqcn}` 与各 Split 独占的 `assets/asl-services/{module}/{fqcn}`，按模块名排序并按实现类名去重，同时兼容多 Split 分包与 universal 单包 |
| 按指纹热刷新（`SplitServiceCache`） | `EmployeeFactoryRegistry`、`RuntimePermissionRegistry`、`FeatureHiltBridge`、`ActivityOverride`、`ServiceOverride`，以及 `framework/container/kotlin/driver` 提供的两个平级注册表 `ContainerDriverRegistry` 与 `HostFontImageRegistry`，统一按 `splitSourceDirs` 指纹缓存并在分包变化时自动刷新；缺失可选 Split 时抛出 `FeatureNotInstalledException` |
| Release 混淆保留 | 混淆规则显式保留 `EmployeeFactory`、`ContainerDriver`、`HostFontImage`、`ServiceOverride`、`ActivityOverride` 与 `FeatureHiltContributor` 的实现类及其无参构造器 |

---

## 进程树

进程树用来解决“谁创建的进程由谁负责、父死子必收、全局名字不冲突，以及 512 槽位紧张时先回收空闲进程而不误杀活跃容器”四个问题：

| 规则 | 契约 |
|---|---|
| 父子关系 | `employees.parent` 记录创建者。顶层进程由 `Supervisor.spawn` 创建，子进程由父进程调用 `EmployeeHost.spawn` 创建（父进程已不在世时直接拒绝），`EmployeeHost` 对象本身就代表调用者身份 |
| 级联回收 | 停止任意 Employee 之前，先递归停止它的全部后代；父进程意外死亡时，Supervisor 自动停止其所有后代（因此 `executor`/`graphics`/`tpm` 的存活期不会超过所属 `sentry`，引擎拉起的 `sentry` 也不会超过 `engine`） |
| 全局唯一名 | 顶层进程与具名子 Employee（如 `graphics:{containerId}`）共用同一个全局唯一名字空间；已有同名记录时 `spawn` 直接报错 |
| 死亡记录 | 命名的非常驻顶层 Employee 意外死亡后，记录会保留为 `DEAD` 并记录退出码（未主动上报 `exited` 时记 `137`），直到调用 `stopEmployee` 才删除；主动停止或未命名实例死亡后直接删记录 |
| 常驻与共享单例 | `Persistent` Employee（`engine`）意外死亡后会按退避策略自动重启：间隔从 `1 s` 翻倍至 `60 s`，连续存活满 `60 s` 后重置退避；`SharedSingleton` 通过 `ensureSingleton` 按需拉起或自愈，支持 `trim()` 回收与 `idleTimeout` 自动退出 |
| 512 槽位压力 | 槽位耗尽时，并发调用所有 `READY` 状态 Employee 的 `EmployeeControl.trim()`，最多等待 `20 s` 让出槽位后重试一次，绝不强行终止活跃 guest |

控制面三个核心接口的分工如下（完整协议与协程实现见 [Binder 协议](../ipc/binder.md)）：

| 接口 | 调用方 -> 接收方 | 核心方法 |
|---|---|---|
| `Supervisor` | App / DevToolsProvider / 测试 -> Supervisor | `spawn`、`find`、`listEmployees`、`stopEmployee` |
| `EmployeeHost` | Employee -> Supervisor（每实例专属） | `spawn`、`ensureSingleton`、`peekSingleton`、`stop`、`exited`、`acquireForegroundService`、`releaseForegroundService` |
| `EmployeeControl` | Supervisor -> `EmployeeService` | `connect`、`attachHost`、`children`、`trim`、`@Oneway stop(expectedId)` |

### 调度组

Android 会按进程状态把进程放进不同的 `/proc/{pid}/cpuset` 和 cpu cgroup。服务进程必须由携带 `BIND_IMPORTANT` 的绑定方拉起，才能继承更高的调度组，否则最高只能停留在 `foreground`：

- Supervisor 始终以 `BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定所有 Employee；主进程通过 `SupervisorClient` 引用计数租约，以 `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定 Supervisor。
- `:supervisor` 进程内部的 `DevToolsProvider` 通过 `SupervisorClient.serviceIntent(context)` 建立 `flags=0` 的 `SupervisorConnector`；临时探活场景统一使用 `SupervisorClient.withSupervisorIfRunning`。
- 应用在前台时，整棵进程树一起进入 `top-app`；退到后台后随 FGS 回到 `foreground`，同时继续保持双跳能力继承。在高通 WALT 调度器上，只有 `top-app` 会开启 `cpu.uclamp.colocate`，退到 `foreground` 后，高频交接任务的 `sentry` 与 `executor` 线程大多会被限制在小核运行。

---

## 并发结构、事务与身份边界

为了防止 Binder 线程池被耗尽或数据库锁与内存锁互相死锁，进程管理层遵循三条并发纪律：

- **短锁与事务分离**：管理器的协程 `Mutex` 只保护短时间的内存状态与进行中的任务表，绝不把 Binder 调用、I/O、死亡等待或 Employee 初始化包进锁里。Room 挂起事务采用「先预留槽位 → 事务外向 AMS 发起绑定并调用 `attachHost` → 再条件提交 `READY` 或确认死亡后释放」三步模式（流程见[存储布局](../../architecture/storage-layout.md)），事务内绝不反向获取管理器锁。
- **结构化协程树**：`SupervisorService` 与 `EmployeeService` 都继承 `LifecycleService`，以 `lifecycleScope` 为根并将后台工作切到 `Dispatchers.IO`（业务子类本身就是 `LifecycleOwner`，可直接传给 CameraX 等框架）。在 `ON_DESTROY` 取消 `lifecycleScope` 之前，Service 会以 `CoroutineStart.UNDISPATCHED` 在 `withContext(NonCancellable + Dispatchers.IO)` 中完成有界解绑、`onClose()` 与终结清理，不阻塞主线程。
- **异步分流**：所有会阻塞、做 I/O、持锁或触发级联动作的接口，都通过 [`framework/binder`](../ipc/binder.md#协程异步-binder-rpcframeworkbinder) 声明为 `suspend fun`，微秒级释放 Binder 线程。`IExecutor` 控制面则由 Sentry 的 Go 层与 Executor 的 Rust 层通过 NDK Binder 直连，不经过 Kotlin 层。

```mermaid
flowchart LR
    subgraph SupProc[":supervisor 进程"]
        S["SupervisorService.lifecycleScope"] --> Startup["启动恢复任务"]
        S --> Manager["EmployeeManager 连接任务"] --> B1["ServiceBinding 子 Job"]
        S --> T["EmployeeTree 常驻监控子 Job"]
        Edge["DevToolsProvider 独立 Scope"] --> Conn["SupervisorConnector"]
        Edge --> Sess["每 CLI 会话 SupervisorJob"]
    end
    subgraph EmpProc["各 Employee 进程"]
        E["EmployeeService.lifecycleScope"] --> R["业务自身任务"]
        E --> Ch["子绑定组 Job"] --> B2["ServiceBinding 子 Job"]
    end
```

### 身份核对与显示名边界

| 维度 | 权威来源与边界 |
|---|---|
| `EmployeeType`、父进程、名字、出生配置 | 由 Supervisor 事务唯一确定；进程存活期间不可重设 |
| 组件槽位与 endpoint | 以 `EmployeeManager` 发起的实际绑定为准，不接受进程自报注册 |
| `instanceToken` / PID / TID | 仅用于区分重建、内部协商与诊断日志，绝不作为授权、认养或跨进程查杀的凭证 |
| 组件释放 | 必须等到对应的 `EmployeeControl` Binder 确认死亡或创建进入终态，不靠超时猜测 |
| Linux 进程显示名 | `engine`（`dockerd`）与 `sentry`（`runsc-sandbox`）在 Go 入口写入 `comm`/`argv`，`executor` 通过 [`IExecutor.setProcessName`](../ipc/executor-channel.md#setprocessname) 同步代表 ThreadGroup 名（空闲时显示为 `swapper`）；改名失败只记日志，不影响 AMS 组件名、`EmployeeId` 或死亡确认 |

`EmployeeId` 标识的是 Android 进程的一次出生，与 gVisor 里的 guest PID 相互独立；同 UID 权限共享与执行线程 seccomp 边界见[安全模型](../../architecture/security.md)。
