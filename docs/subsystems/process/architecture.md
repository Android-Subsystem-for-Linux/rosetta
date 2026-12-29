# Supervisor / Employee 进程树与服务架构

[文档目录](../../README.md) · [生命周期与复用](lifecycle.md) · [Binder 协议](../ipc/binder.md) · [总体架构](../../architecture/overview.md) · [存储布局](../../architecture/storage-layout.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/process/` · `framework/foundation/kotlin/` · `framework/container/kotlin/` · `contracts/parcel/process/` · `runtime/sentry/kotlin/` · `runtime/executor/kotlin/`

**ASL 采用两层通用进程架构：`:supervisor` 进程中的 `SupervisorService` 是全应用唯一前台服务（FGS），只管理通用 Employee 进程树与动态 FGS 租约，不感知容器、Docker 或 runsc。** 每个 Employee 进程承载一个继承自 `EmployeeService` 的业务 `Service` 子类，经 `SplitComponentFactory` 512 虚拟槽位分派与 Hilt 注入完成单次出生绑定；10 类角色的业务分工与分包归属见[总体架构](../../architecture/overview.md)。

```mermaid
flowchart TB
    Entry["App · DevToolsProvider · 测试"] -->|"Supervisor (BIND_INCLUDE_CAPABILITIES)"| Service["SupervisorService（:supervisor 唯一 FGS）"]
    Service --> Tree["EmployeeTree：父子关系 · 级联 · 常驻与单例"]
    Tree --> EM["EmployeeManager：512 虚拟槽位 · 出生与死亡"]
    EM --> DB[("Room supervisor.db")]
    EM -->|"原子写入"| Handoff["no_backup/employee-slots/{slot}"]
    EM -->|"BIND_INCLUDE_CAPABILITIES"| SCF["SplitComponentFactory · EmployeeServiceOverride"]
    Handoff -.->|"instantiateService 读取"| SCF
    SCF -->|"零参构造 + EmployeeBirthStore"| ES["具体 EmployeeService 子类（10 类角色）"]
    ES -->|"EmployeeHost（独立身份 + FGS 租约）"| Tree
```

---

## 管理链与职责边界

| 组件 | 模块与职责 |
|---|---|
| `SupervisorService` | `framework/process/runtime`；唯一 FGS，公开 `Supervisor` 接口与启动恢复就绪门，注入 `StartupEngine`、`EmployeeFactoryRegistry`、`EmployeeSlotHandoff`；`:supervisor` 不加载 Go 或 Rust 执行端 |
| `EmployeeTree` | 维护进程树语义（`spawn`/`find`/`listEmployees`/`stopEmployee`）、父死级联回收、命名死亡记录、常驻退避重启与槽位压力回收；为每个 Employee 签发专属 `EmployeeHost` |
| `EmployeeManager` | 维护共同生命周期与 512 虚拟槽位池；`bindService` 前经 `EmployeeSlotHandoff` 原子写入出生交接文件，确认死亡后先删交接文件再释放槽位 |
| `SupervisorDatabase` / `EmployeeStore` | `framework/process/runtime`；持久化出生记录、父子关系、全局唯一名、退出码与槽位游标（Room / SQLite 引擎、事务边界与 `BOOT_COUNT` 契约见[存储布局](../../architecture/storage-layout.md)）；`:supervisor` 启动任务同时清理孤儿 `zstd-bundles` |
| `EmployeeServiceOverride` | `@AutoService(ServiceOverride::class)`；在 `SplitComponentFactory.instantiateService` 拦截 `EmployeeSlot0..511`，一次性认领 `EmployeeBirthStore` 并调用零参 `EmployeeFactory.createService()`；缺包、损坏或重复出生返回 `RejectedEmployeeService` 自杀 |
| `EmployeeService` / `ManagedSessionService` | `framework/process/api` 公共基类（零参构造）；在 `onCreate()` 经 Hilt 注入 `EmployeeBirth` 与 `EmployeeFactoryRegistry`，默认 `createEndpointBinder()` 返回空令牌 `Binder()`，统一托管 `retainSelf` 保活、空闲回收、自终止与幂等死亡观察 |
| `ProcessHiltModule` | `@InstallIn(SingletonComponent::class)` 统一提供 `@Singleton` 的 `EmployeeFactoryRegistry`、`EmployeeSlotHandoff`、`EmployeeBirthStore` 与 `EmployeeBirth` |
| `DevToolsProvider` | `devtools/kotlin`（[DevTools 概览](../devtools/overview.md)）；驻留 `:supervisor` 复用唯一 FGS 以避开 Cached App Freezer，仅经公开 `Supervisor`/`SentryControl` 协作 |

### 前台服务通知与插件化动态 FGS 租约

`SupervisorService` 声明与默认通知资源（渠道文案 `notification_*`、图标 `ic_notification_key` 与强调色 `notification_color`）由 `framework/process/runtime` 提供，App 可经资源合并覆写。框架自身清单仅声明 `FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_SPECIAL_USE` 与 `foregroundServiceType="specialUse"`，不含硬件业务权限：

- **构建期聚合**：各硬件模块在自身清单声明所需 FGS 类型与权限（如音频 `microphone` + `RECORD_AUDIO`、摄像头 `camera` + `CAMERA`、USB 直通 `connectedDevice` + `FOREGROUND_SERVICE_CONNECTED_DEVICE`），构建期聚合至 `base` 清单而不引入扩展代码，即使可选 Split 独立分发后 `SupervisorService` 仍保留完整声明。
- **运行期自省与仲裁**：`SupervisorService` 启动时通过 `PackageManager.getServiceInfo(...).foregroundServiceType` 读取最终合并掩码交由 `SupervisorFgsController` 仲裁。业务服务调用 `EmployeeService.acquireForegroundService(typeMask, onRevoked): ForegroundLease?` 租借 `ServiceInfo.FOREGROUND_SERVICE_TYPE_*` 位掩码；控制器原子合并并发租约、监听调用方 Binder 死亡自动回收，释放后保留 5 s 降级宽限期，遇 `SecurityException` 或 `ForegroundServiceStartNotAllowedException` 时回滚并拒绝。
- **认养重放与双跳能力继承**：Supervisor 重启认养触发 `onHostAttached` 时，框架自动重放活跃租约（系统拒绝时回调 `onRevoked`）。`:main -> :supervisor`（`SupervisorClient`）与 `:supervisor -> :employeeN`（`EmployeeManager`）均携带 `Context.BIND_INCLUDE_CAPABILITIES`，将前台与 FGS 的麦克风/摄像头后台访问能力透传至业务 Employee。

CLI 启动与系统重建共用同一配置；点击通知以 `NEW_TASK | SINGLE_TOP` 回到宿主 launcher 任务，通知权限获准后复用同一通知 ID 重发通知而不重建 Employee（用户侧说明见[运行指南](../../guide/running.md)）。

---

## 服务注册（`EmployeeFactory` 与 `EmployeeService`）

每个业务服务直接继承零参构造的 `EmployeeService<Arguments>` 或 `ManagedSessionService`，在同类内部提供标注 `@AutoService(EmployeeFactory::class)` 的无参 `Factory`。框架不维护中央类型枚举、反射分发或 512 个空壳 Service 子类；需要自身 Hilt 依赖的业务服务独立标注 `@AndroidEntryPoint`。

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

需要暴露自定义控制面 Binder 的服务覆写 `createEndpointBinder()` 并由调用方经 KSP2 生成的 `<Interface>Binder.asClient(binder)` 访问；纯 Unix 套接字服务（`audio`、`camera`、`codec`、`tpm`）直接继承默认空令牌 `Binder()`，零 `@BinderService` 样板。

| `EmployeeService` / `EmployeeFactory` 成员 | 调用时机与语义 | 默认 |
|---|---|---|
| `launchPolicy` | `OnDemand`（按需多实例）、`Persistent`（常驻并退避重启）或 `SharedSingleton`（按需单实例，支持 `idleTimeout` 与压力回收） | `OnDemand` |
| `retainSelf` | `createEndpointBinder()` 后、`onStartEmployee()` 前建立自身保活绑定，持续至 `onClose()` 完成 | `false` |
| `isIdle` | 驱动 `SharedSingleton` 的 `idleTimeout` 自动退出及 `trim()` 回收；变更时调用 `notifyIdleStateChanged()` | `false` |
| `createEndpointBinder` | `connect()` 首次启动时构造业务 endpoint `IBinder` | `Binder()` |
| `onStartEmployee` | `createEndpointBinder()` 与 `retainSelf` 完成后执行一次性业务初始化 | 空实现 |
| `onHostAttached` | 创建后 READY 前以及 Supervisor 重启认养时交付新 `EmployeeHost` | 空实现 |
| `collectChildren` | Supervisor 认养时返回本 Employee 绑定的子进程 `EmployeeRef` 列表 | 空列表 |
| `onTrim` | 512 槽位耗尽时释放可重建资源或退出空闲单例（Sentry 据此退役空闲 `executor`） | 空实现 |

### 服务清单与参数边界

下表列出 10 类注册角色的框架层启动契约（完整业务职责与动态分包映射见[总体架构](../../architecture/overview.md)）：

| `EmployeeType` | 启动策略与父进程 | `retainSelf` | 不可变出生参数（`Parcelable`） | Endpoint Binder |
|---|---|---|---|---|
| `engine` | `Persistent`，无父进程，名 `engine` | `true` | `EmptyArgument`（`contracts/parcel/process`） | `EngineControl` |
| `audio` | `SharedSingleton(idleTimeout=null)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | 默认空令牌 `Binder()` |
| `bluetooth` | `SharedSingleton(idleTimeout=60s)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | `BluetoothControl` |
| `codec` | `SharedSingleton(idleTimeout=60s)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | 默认空令牌 `Binder()` |
| `camera` | `SharedSingleton(idleTimeout=60s)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | 默认空令牌 `Binder()` |
| `inference` | `SharedSingleton(idleTimeout=null)`，无父进程 | `true` | `EmptyArgument`（`contracts/parcel/process`） | `InferenceControl` |
| `sentry` | `OnDemand`，父进程 `engine` 或无 | `true` | `SentryArguments`（`contracts/parcel/hosted`：`containerId`/`specJson`/`rootfs`/可选 `bundlePath`） | `SentryControl` |
| `graphics` | `OnDemand`，`sentry` 子进程 `graphics:{id}` | `true` | `GraphicsArguments`（`runtime/graphics/kotlin/server`：`containerId`/可选 `vulkanDriverSpec`） | `GraphicsControl` |
| `tpm` | `OnDemand`，`sentry` 子进程 `tpm:{id}` | `true` | `TpmArguments`（`runtime/tpm/kotlin`：`containerId`/可选 `slotName`） | 默认空令牌 `Binder()` |
| `executor` | `OnDemand`，`sentry` 子进程 | `false` | `ExecutorArguments`（`contracts/parcel/hosted`：`nativeThreads`） | `IExecutor`（NDK Binder） |

出生参数仅含不可变值对象，不携带 FD、Binder 或原生堆指针；资源在专用引导方法交付。`EmployeeStore` 使用 `EmployeeFactory.argumentsSerializer` 将出生参数持久化为 JSON，`Parcelable` 仅用于 IPC。

### 单次出生绑定与双路 SPI 发现

| 机制 | 契约 |
|---|---|
| 1:1 不可变出生绑定 | 每个活 Employee 进程经 `EmployeeBirthStore.claimOnce` 终生仅绑定一个 `EmployeeService`；同组件重复绑定核对 `asl.employee.id` 返回活实例，不匹配返回 `null` 绑定；二次实例化或交接缺失/损坏/缺包由 `RejectedEmployeeService` 自杀。恢复前 `EmployeeTree.recover()` 先调用 `purgeUnknownTypes()` 与 `pruneSlotHandoffs()` 清理已卸载 Split 残留 |
| 双路 SPI 扫描（`ApkServiceLoader`） | 在 `isolatedSplits="false"` 下合并 `META-INF/services/{fqcn}` 与各 Split 独占的 `assets/asl-services/{module}/{fqcn}`，按模块名排序并按实现类名去重，兼容多 Split 与 universal 单包 |
| 按指纹热刷新（`SplitServiceCache`） | `EmployeeFactoryRegistry`、`RuntimePermissionRegistry`、`FeatureHiltBridge`、`ActivityOverride`、`ServiceOverride`，以及 `framework/container/kotlin:driver` 提供的两个平级注册表 `ContainerDriverRegistry` 与 `HostFontImageRegistry`，统一按 `splitSourceDirs` 指纹缓存并在变化时刷新；缺失可选 Split 抛出 `FeatureNotInstalledException` |
| Release 混淆保留 | 混淆规则保留 `EmployeeFactory`、`ContainerDriver`、`HostFontImage`、`ServiceOverride`、`ActivityOverride` 与 `FeatureHiltContributor` 实现类及无参构造器 |

---

## 进程树

| 规则 | 契约 |
|---|---|
| 父子关系 | `employees.parent` 记录创建者；顶层由 `Supervisor.spawn` 创建，子进程由父进程 `EmployeeHost.spawn` 创建（父进程不在世时拒绝），`EmployeeHost` 对象本身即调用者身份 |
| 级联回收 | 停止任意 Employee 前先递归停止全部后代；父进程意外死亡时由 Supervisor 停止其后代（`executor`/`graphics`/`tpm` 不超过所属 `sentry`，引擎 `sentry` 不超过 `engine`） |
| 全局唯一名 | 顶层与具名子 Employee（如 `graphics:{containerId}`）共享全局唯一名字空间；同名记录存在时 `spawn` 报错 |
| 死亡记录 | 命名的非常驻顶层 Employee 意外死亡后保留为 `DEAD` 及退出码（未上报 `exited` 记 `137`）直至 `stopEmployee` 删除；主动停止或未命名实例死亡直接删记录 |
| 常驻与共享单例 | `Persistent`（`engine`）意外死亡后从 `1 s` 翻倍退避重启至 `60 s`，连续存活满 `60 s` 重置；`SharedSingleton` 经 `ensureSingleton` 按需拉起或自愈，支持 `trim()` 与 `idleTimeout` 退出 |
| 512 槽位压力 | 槽位耗尽时并发调用所有 `READY` Employee 的 `EmployeeControl.trim()`，最多等待 `20 s` 释放槽位后重试一次，不终止活跃 guest |

控制面接口分工（完整协议与协程实现见 [Binder 协议](../ipc/binder.md)）：

| 接口 | 调用方 -> 接收方 | 核心方法 |
|---|---|---|
| `Supervisor` | App / DevToolsProvider / 测试 -> Supervisor | `spawn`、`find`、`listEmployees`、`stopEmployee` |
| `EmployeeHost` | Employee -> Supervisor（每实例专属） | `spawn`、`ensureSingleton`、`peekSingleton`、`stop`、`exited`、`acquireForegroundService`、`releaseForegroundService` |
| `EmployeeControl` | Supervisor -> `EmployeeService` | `connect`、`attachHost`、`children`、`trim`、`@Oneway stop(expectedId)` |

### 调度组

Android 按进程状态将进程放入 `/proc/{pid}/cpuset` 与 cpu cgroup，服务进程仅从携带 `BIND_IMPORTANT` 的绑定方继承调度组（否则最高到 `foreground`）：

- Supervisor 以 `BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定所有 Employee；主进程通过 `SupervisorClient` 引用计数租约以 `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定 Supervisor。
- `:supervisor` 内的 `DevToolsProvider` 经 `SupervisorClient.serviceIntent(context)` 建立 `flags=0` 的 `SupervisorConnector`；临时探活场景统一使用 `SupervisorClient.withSupervisorIfRunning`。
- 前台时整棵进程树进入 `top-app`，退后台后随 FGS 回到 `foreground` 并保持双跳能力继承。在高通 WALT 调度器上，仅 `top-app` 开启 `cpu.uclamp.colocate`，退至 `foreground` 后高频交接的 `sentry` 与 `executor` 线程大多会被限制在小核。

---

## 并发结构、事务与身份边界

- **短锁与事务分离**：管理器协程 `Mutex` 只保护短时内存状态与在途任务，绝不包住 Binder、I/O、死亡等待或角色初始化；Room 挂起事务（预留 -> 事务外 AMS 绑定与 `attachHost` -> 条件提交 `READY` 或死亡后释放，流程见[存储布局](../../architecture/storage-layout.md)）不反向获取管理器锁。
- **结构化协程树**：`SupervisorService` 与 `EmployeeService` 均继承 `LifecycleService`，以 `lifecycleScope` 为根并将后台任务切至 `Dispatchers.IO`（业务子类本身即 `LifecycleOwner`，可直接传给 CameraX 等框架）。`ON_DESTROY` 取消 `lifecycleScope` 前，Service 以 `CoroutineStart.UNDISPATCHED` 在 `withContext(NonCancellable + Dispatchers.IO)` 中完成有界解绑、`onClose()` 与终结，不阻塞主线程。
- **异步分流**：阻塞、I/O、持锁与级联接口经 [`framework/binder`](../ipc/binder.md#协程异步-binder-rpcframeworkbinder) 声明为 `suspend fun`，微秒级释放 Binder 线程；`IExecutor` 控制面由 Sentry Go 与 Executor Rust 经 NDK Binder 直连，不经 Kotlin。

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
| 角色、父进程、名字、出生配置 | Supervisor 事务创建；活进程不可重设 |
| 组件槽位与 endpoint | `EmployeeManager` 发起的实际绑定，不接受自注册 |
| `instanceToken` / PID / TID | 仅用于区分重建、内部协商与诊断，不作为授权、认养或跨进程查杀凭证 |
| 组件释放 | 必须等待对应 `EmployeeControl` Binder 死亡或创建终态，不靠超时猜测 |
| Linux 进程显示名 | `engine`（`dockerd`）、`sentry`（`runsc-sandbox`）在 Go 入口写入 `comm`/`argv`，`executor` 经 [`IExecutor.setProcessName`](../ipc/executor-channel.md#setprocessname) 同步代表 ThreadGroup 名（空闲为 `swapper`）；失败只记日志，不影响 AMS 组件名、`EmployeeId` 或死亡确认 |

`EmployeeId` 标识一次 Android 进程出生，与 gVisor guest PID 相互独立；同 UID 权限共享与执行线程 seccomp 边界见[安全模型](../../architecture/security.md)。
