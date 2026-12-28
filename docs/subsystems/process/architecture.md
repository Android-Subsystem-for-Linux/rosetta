# Supervisor / Employee 进程树与服务架构

[文档目录](../../README.md) · [生命周期与复用](lifecycle.md) · [Binder 协议](../ipc/binder.md) · [模块与槽位清单](../../architecture/modules.md#虚拟槽位清单生成) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/process/` · `framework/foundation/kotlin/` · `framework/container/kotlin/` · `contracts/parcel/process/` · `runtime/sentry/kotlin/` · `runtime/executor/kotlin/`

**ASL 采用两层进程架构：`SupervisorService` 是 `:supervisor` 进程中的唯一前台服务（FGS），只管理通用 Employee 进程树，不感知容器、Docker 或 runsc。** 每个 Employee 进程直接承载继承自 `EmployeeService` 的具体业务 `Service` 子类（`engine`、`sentry`、`executor` 及可选的 `audio`、`bluetooth`、`codec`、`camera`、`graphics`、`inference`、`tpm`），经 `SplitComponentFactory` 虚拟槽位分派与 Hilt 注入，父子关系、动态 FGS 租约与生命周期策略由框架统一托管。

```mermaid
flowchart TB
    Entry["App / DevToolsProvider / 测试"] -->|"Supervisor (BIND_INCLUDE_CAPABILITIES)"| Service["SupervisorService（唯一 FGS）<br/>运行期自省 Manifest 掩码 · SupervisorFgsController"]
    Service --> Tree["EmployeeTree<br/>父子关系 · 级联 · 命名 · 常驻与共享单例"]
    Tree --> EM["EmployeeManager<br/>出生 · 槽位交接 · 绑定 · 认养 · 死亡"]
    EM --> DB[("Room / supervisor.db")]
    EM -->|"原子写入"| Handoff["noBackupFilesDir/employee-slots/&lt;slot&gt;"]
    EM -->|"BIND_INCLUDE_CAPABILITIES"| SCF["SplitComponentFactory<br/>EmployeeServiceOverride（虚拟槽位 0..511）"]
    Handoff -.->|"instantiateService 读取"| SCF
    SCF -->|"零参构造 + Hilt EmployeeBirthStore"| ES["具体 EmployeeService 子类<br/>engine · audio · bluetooth · codec · camera · inference · sentry · graphics · tpm · executor"]
    ES -->|"EmployeeHost（每 Employee 独立身份 + FGS 租约）"| Tree
```

---

## 管理链与职责边界

| 组件 | 所在模块与职责 |
|---|---|
| `SupervisorService` | `framework/process/runtime`；唯一 FGS，公开 `Supervisor` 接口与启动恢复后的就绪门，`@Inject` 注入 `StartupEngine`、`EmployeeFactoryRegistry` 与 `EmployeeSlotHandoff`；`:supervisor` 不加载 Go 或 Rust 执行端 |
| `EmployeeTree` | 维护进程树语义（`spawn`/`find`/`list`/`stop`）、父死级联回收、命名死亡记录、常驻退避重启与槽位压力回收；为每个 Employee 签发专属 `EmployeeHost` |
| `EmployeeManager` | 维护共同生命周期与 512 虚拟槽位池；`bindService` 前经 `EmployeeSlotHandoff` 原子写入出生交接文件，死亡后先删交接文件再释放槽位 |
| `SupervisorDatabase` / `EmployeeStore` | Room 2.8.5 + `BundledSQLiteDriver()` 挂起事务（`androidx.sqlite:sqlite-bundled:2.7.1`，与 `libasl.webui.so` 共用全 APK 唯一 `libsqliteJni.so`，SQLite 3.50.1），持久化出生记录、父子关系、唯一名、退出码与槽位游标；`:supervisor` 经 `SupervisorStartupTasks` 预初始化数据库（`openDatabase`，设备重启清空表与交接目录）并隔离清理孤儿 Zstd 解压目录（`pruneOrphanZstdBundles`，`ISOLATE`） |
| `EmployeeServiceOverride` | `@AutoService(ServiceOverride::class)`；在 `SplitComponentFactory.instantiateService` 拦截 `EmployeeSlot0..511`，一次性原子认领 `EmployeeBirthStore` 并调用零参 `EmployeeFactory.createService()`；缺包/损坏/重复出生返回 `RejectedEmployeeService` 自杀 |
| `EmployeeService` / `ManagedSessionService` | `framework/process/api` 公共抽象基类（零参构造，直接被 10 类业务服务继承）；在 `onCreate()` 经 Hilt `EmployeeServiceEntryPoint` 注入进程级 `EmployeeBirth` 与 `EmployeeFactoryRegistry`，默认 `createEndpointBinder()` 返回空令牌 `Binder()`，处理 `retainSelf` 保活、空闲回收、自终止与幂等死亡观察 |
| `ProcessHiltModule` | `@InstallIn(SingletonComponent::class)` 统一提供 `@Singleton` 的 `EmployeeFactoryRegistry`、`EmployeeSlotHandoff`、`EmployeeBirthStore` 与 `EmployeeBirth` |
| `EmployeeFactoryRegistry` | 经 `SplitServiceCache` 按 `splitSourceDirs` 指纹缓存 `EmployeeType → EmployeeFactory` 映射并按需实时刷新 |
| `DevToolsProvider` | `devtools/kotlin` 的 [CLI 接入层](../devtools/overview.md)；驻留 `:supervisor` 复用唯一 FGS 以避开 Cached App Freezer，仅经公开 `Supervisor`/`SentryControl` 操作容器 |

### 前台服务通知与插件化动态 FGS 租约

`SupervisorService` 声明与默认通知资源随 `framework/process/runtime/src/main/res/` 提供，App 可按需经资源合并覆写：

- **渠道与文案**：`notification_channel_name`、`notification_channel_description`、`notification_title`、`notification_text`、`notification_expanded_text`
- **图标与强调色**：`ic_notification_key`、`notification_color`

`framework/process/runtime` 自身清单保持纯净，仅声明 `FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_SPECIAL_USE` 与 `foregroundServiceType="specialUse"`，不含硬件业务权限：

- **构建期权限与类型聚合**：
  - 硬件模块通过 `kt_android_module` 的 `service_fgs_types` 属性与自身清单声明 FGS 类型和权限，例如 `runtime/audio` 声明 `microphone` + `RECORD_AUDIO`，`runtime/camera` 声明 `camera` + `CAMERA`，`runtime/sentry` 声明 `connectedDevice` + `FOREGROUND_SERVICE_CONNECTED_DEVICE`。
  - `app/BUILD.bazel` 经 `bazel/rules/fgs_manifest.bzl`（`merged_fgs_manifest`）与纯清单库 `feature_permissions` 将声明并入 `base` 清单，不引入扩展代码或 AAR。
  - 各可选 Split APK 独立分发后，`SupervisorService` 仍保留完整 FGS 类型与权限声明，由 `apk_audit_test` 校验闭环。
- **运行期自省与仲裁**：
  - `SupervisorService` 启动时通过 `PackageManager.getServiceInfo(...).foregroundServiceType` 读取最终合并掩码交由 `SupervisorFgsController` 仲裁。
  - 业务服务直接通过 `EmployeeService.acquireForegroundService(typeMask, onRevoked): ForegroundLease?` 租借 `ServiceInfo.FOREGROUND_SERVICE_TYPE_*` 位掩码。
  - `SupervisorFgsController` 原子合并并发租约、监听调用方 Binder 死亡自动回收，释放后保留 5 秒降级宽限期；遇到 `SecurityException` 或 API 31+ `ForegroundServiceStartNotAllowedException` 时回滚租约并返回拒绝。
  - Supervisor 重启认养触发 `onHostAttached` 时，框架内部自动重放活跃租约，若系统拒绝则回调 `onRevoked`。
- **双跳能力继承**：`:main → :supervisor`（`SupervisorClient`）与 `:supervisor → :employeeN`（`EmployeeManager`）均携带 `Context.BIND_INCLUDE_CAPABILITIES`，将前台 App 与 `:supervisor` FGS 的麦克风/摄像头后台访问能力透传至业务 Employee。

CLI 启动与系统重建共用同一配置；点击通知以 `NEW_TASK | SINGLE_TOP` 回到宿主 launcher 任务。通知权限获准后复用同一通知 ID 重发通知，不重建 Employee。用户侧说明见[运行容器](../../guide/running.md#1-环境与安装)。

---

## 服务注册（`EmployeeFactory` 与 `EmployeeService`）

每个业务服务直接继承零参构造的 `EmployeeService<Arguments>` 或 `ManagedSessionService`，在同类内部提供公开无参的 `Factory`，标注 `@AutoService(EmployeeFactory::class)`，由 `auto-service-ksp` 生成 `META-INF/services/`。框架不维护中央类型枚举、反射分发或 512 个空壳 Service 子类；若某业务服务需要注入自身 Hilt 依赖，可独立标注 `@AndroidEntryPoint`。

```kotlin
sealed interface EmployeeLaunchPolicy<out Arguments : Parcelable> {
    data object OnDemand : EmployeeLaunchPolicy<Nothing>
    data class Persistent<Arguments : Parcelable>(val arguments: Arguments) : EmployeeLaunchPolicy<Arguments>
    data class SharedSingleton<Arguments : Parcelable>(
        val arguments: Arguments,
        val idleTimeout: Duration? = null,
    ) : EmployeeLaunchPolicy<Arguments>
}

abstract class EmployeeFactory<Arguments : Parcelable>(
    val type: EmployeeType,
    val argumentsType: Class<Arguments>,
    val argumentsSerializer: KSerializer<Arguments>,
    val launchPolicy: EmployeeLaunchPolicy<Arguments> = EmployeeLaunchPolicy.OnDemand,
    private val serviceFactory: () -> EmployeeService<Arguments>,
)

abstract class EmployeeService<Arguments : Parcelable> : LifecycleService() {
    protected lateinit var factories: EmployeeFactoryRegistry
    protected val arguments: Arguments
    protected val scope: CoroutineScope

    protected open val retainSelf: Boolean get() = false
    protected open val isIdle: Boolean get() = false
    protected open fun createEndpointBinder(): IBinder = Binder()
    protected open suspend fun onStartEmployee() {}
    protected open suspend fun onHostAttached(host: EmployeeHost) {}
    protected open suspend fun collectChildren(): List<EmployeeRef> = emptyList()
    protected open suspend fun onTrim() {}
    protected abstract suspend fun onClose()
}
```

需要暴露自定义控制面 Binder 的服务覆写 `createEndpointBinder()` 并由调用方经 KSP 生成的 `<Interface>Binder.asClient(binder)` 访问；纯 Unix 套接字服务（`AudioService`、`CameraService`、`CodecService`、`TpmService`）直接继承默认空令牌 `Binder()`，零 `@BinderService` 样板。

| 成员 | 调用时机与语义 | 默认 |
|---|---|---|
| `launchPolicy` | `OnDemand`（按需多实例）、`Persistent`（Supervisor 常驻并退避重启）或 `SharedSingleton`（按需单实例，支持空闲超时与压力回收） | `OnDemand` |
| `retainSelf` | `createEndpointBinder()` 后、`onStartEmployee()` 前由 `EmployeeService` 建立自身保活绑定，持续至 `onClose()` 完成 | `false` |
| `isIdle` | 驱动 `SharedSingleton` 的 `idleTimeout` 自动退出及 `trim()` 回收；状态变更时通知 `notifyIdleStateChanged()` | `false` |
| `createEndpointBinder` | `connect()` 首次启动时构造业务 endpoint `IBinder` | `Binder()` |
| `onStartEmployee` | `createEndpointBinder()` 与 `retainSelf` 完成后执行一次性业务初始化 | 空实现 |
| `onHostAttached` | 创建后 READY 前以及 Supervisor 重启认养时调用，交付新 `EmployeeHost` | 空实现 |
| `collectChildren` | Supervisor 认养时返回本 Employee 绑定的子进程 `EmployeeRef` 列表 | 空列表 |
| `onTrim` | 512 槽位耗尽时释放可重建资源或退出空闲单例；Sentry 据此退役空闲 executor | 空实现 |

### 服务清单与参数边界

| 服务类型 | 策略与父进程 | 保活 | 出生参数 | 业务能力与专题 |
|---|---|---|---|---|
| `engine`（可选） | `Persistent`，无父进程，名 `engine` | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 首次 `onHostAttached` 启动 `dockerd` + embedded `containerd`，按 task 派生 `sentry` |
| `audio`（可选） | `SharedSingleton`，无父进程 | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 全局嵌入式 PulseAudio 17.0 + Oboe 输出与按需采集（租借 `microphone` FGS），见[音频子系统](../media/audio.md) |
| `bluetooth`（可选） | `SharedSingleton(idleTimeout=60s)`，无父进程 | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 全局按需蓝牙桥接（`<dataDir>/run/bluetooth/bt.sock`），见[虚拟蓝牙](../devices/bluetooth.md) |
| `codec`（可选） | `SharedSingleton(idleTimeout=60s)`，无父进程 | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 硬件视频编解码服务（Java `MediaCodec` 解码 + Rust NDK `AMediaCodec` 编码 + AHB 池），见[视频编解码](../media/codec.md) |
| `camera`（可选） | `SharedSingleton(idleTimeout=60s)`，无父进程 | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | CameraX 1.7.0 摄像头采集服务（CPU `memfd` + 硬件 AHB 零拷贝，租借 `camera` FGS），见[摄像头子系统](../media/camera.md) |
| `inference`（可选，`split_inference`） | `SharedSingleton(idleTimeout=null)`，无父进程 | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 宿主加速推理服务（每容器隔离 KServe v2 gRPC + `dev.asl.Shm1` 零拷贝 `/dev/shm`），见[加速推理](../inference/overview.md) |
| `sentry` | `OnDemand`，父进程 `engine` 或无 | `retainSelf=true` | `SentryArguments`（`contracts/parcel/hosted`：`containerId`/`specJson`/`rootfs`/可选 `bundlePath`） | 启动 Go Kernel、同进程 decorfs、内置 EROFS 资产池（见[资源与 rootfs](../kernel/assets-and-rootfs.md)）与进程内 USB 原始设备直通（按需租借 `connectedDevice` FGS，见[USB 直通](../devices/usb.md)）；管理 `executor`、具名辅助子进程与共享单例 |
| `graphics`（可选，`split_graphics`） | `OnDemand`，`sentry` 子进程 `graphics:<containerId>` | `retainSelf=true` | `GraphicsArguments`（`runtime/graphics/kotlin/server`：`containerId`/可选 `vulkanDriverSpec`） | 硬件 EGL/Vulkan 探测、Kumquat GPU、虚拟 DRM/KMS、`evdev` 输入集线器与 VSYNC 呈现，见[图形架构](../graphics/architecture.md) |
| `tpm`（可选，`split_tpm`） | `OnDemand`，`sentry` 子进程 `tpm:<containerId>` | `retainSelf=true` | `TpmArguments`（`runtime/tpm/kotlin`：`containerId`/可选 `slotName`） | 每容器虚拟 TPM 2.0 服务（`libtpms`），见[虚拟 TPM](../devices/tpm.md) |
| `executor` | `OnDemand`，`sentry` 子进程 | `retainSelf=false` | `ExecutorArguments`（`contracts/parcel/hosted`：`nativeThreads`） | 构造 NDK Binder `IExecutor`；由父 Sentry 经 `attach` 交付引导配置与 FD，不调用 `EmployeeHost` |

出生参数只包含不可变值对象，不携带 FD、Binder 或原生堆指针；资源在专用引导方法交付。`EmployeeStore` 使用 `EmployeeFactory.argumentsSerializer` 将出生参数持久化为 JSON，`Parcelable` 仅用于 IPC，schema 与 `BOOT_COUNT` 见[存储布局与数据库](../../architecture/storage-layout.md#supervisordb事务与-employee-出生记录)。

#### 进程单次出生绑定与双路 SPI 发现

- **1:1 不可变单次出生绑定**：每个活 Employee 进程经 `EmployeeBirthStore.claimOnce` 终生只实例化并绑定一个 `EmployeeService`；同组件的重复绑定携带 `asl.employee.id` 核对出生 ID 返回活实例，不匹配则返回 `null` 绑定；二次实例化或交接缺失/损坏/缺包由 `RejectedEmployeeService` 自杀。`EmployeeTree.recover()` 解码持久化记录前先经 `EmployeeStore.purgeUnknownTypes()` 清理已卸载可选 Split 残留的未知 `EmployeeType` 行并调用 `pruneSlotHandoffs()` 清理孤儿槽位文件。
- **双路 SPI 合并与热刷新**：

| 机制 | 契约 |
|---|---|
| 双路扫描（`ApkServiceLoader`） | 在 `isolatedSplits="false"` 下同时合并 `META-INF/services/<fqcn>` 与各 Split 独占的 `assets/asl-services/<module>/<fqcn>`，按模块名排序并按实现类名去重后再实例化，同时兼容多 Split 安装与 universal 单包 |
| 按指纹刷新（`SplitServiceCache<T>`） | `EmployeeFactoryRegistry`、`RuntimePermissionRegistry`、`FeatureHiltBridge`、`ActivityOverride`、`ServiceOverride` 与 `ContainerDriverRegistry` 统一按 `splitSourceDirs` 指纹缓存并在变更时刷新 |
| 驱动装配与缺失保护 | `ContainerDriverRegistry`（`framework/container/kotlin:driver`）同时承载 `ContainerDriver` 与 `HostFontImageRegistry`，按显式特性注解校验；缺失可选 Split 时抛出 `FeatureNotInstalledException` |
| 混淆保留 | Release 混淆规则保留 `EmployeeFactory`、`ContainerDriver`、`ServiceOverride`、`ActivityOverride` 与 `FeatureHiltContributor` 类型及提供者无参构造器 |

---

## 进程树

| 规则 | 契约 |
|---|---|
| 父子关系 | `employees.parent` 记录创建者。顶层 Employee 由 `Supervisor.spawn` 创建；子 Employee 由父进程的 `EmployeeHost.spawn` 创建，父进程不在世时拒绝；`EmployeeHost` 对象本身即调用者身份 |
| 级联回收 | 停止任意 Employee 前先递归停止全部后代；父进程意外死亡时 Supervisor 停止其后代。`executor` 与 `graphics`/`tpm` 不超过所属 `sentry`，`engine` 的 `sentry` 不超过 `engine` |
| 全局唯一名 | 顶层与具名子 Employee（如 `graphics:<containerId>`）共享全局唯一名字空间；同名记录存在时 `spawn` 报错 |
| 死亡记录 | 命名的非常驻顶层 Employee 意外死亡后，记录保留为 `DEAD` 与退出码（未上报 `exited` 时记 `137`），直至 `stopEmployee` 删除；主动停止或未命名实例死亡直接删记录 |
| 常驻角色 | `Persistent` 角色（`engine`）意外死亡后从 `1 s` 起翻倍退避重启至 `60 s`，连续存活满 `60 s` 后重置 |
| 共享单例角色 | `SharedSingleton` 角色（`audio`、`bluetooth`、`codec`、`camera`、`inference`）经 `ensureSingleton` 按需拉起或自愈，支持 `trim()` 回收与可选 `idleTimeout` 自动退出 |
| 组件压力 | 512 槽位耗尽时并发调用所有 `READY` Employee 的 `EmployeeControl.trim()`，最多等待 `20 s` 释放槽位后重试一次；不终止活跃 guest |

### 管理接口速览

| 接口 | 调用方 → 接收方 | 核心方法（详见 [Binder 协议](../ipc/binder.md)） |
|---|---|---|
| `Supervisor` | App / DevToolsProvider / 测试 → Supervisor | `spawn`、`find`、`listEmployees`、`stopEmployee` |
| `EmployeeHost` | Employee → Supervisor（每 Employee 独立对象） | `spawn`、`ensureSingleton`、`peekSingleton`、`stop`、`exited`、`acquireForegroundService`、`releaseForegroundService` |
| `EmployeeControl` | Supervisor → `EmployeeService` | `connect`、`attachHost`、`children`、`trim`、`@Oneway stop(expectedId)` |

### 调度组

Android 按进程状态将进程放入 `/proc/<PID>/cpuset` 与 cpu cgroup。服务进程从携带 `BIND_IMPORTANT` 的绑定方继承调度组，否则最高只到 `foreground`。

- Supervisor 以 `BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定所有 Employee。
- 客户端主进程通过 `framework/process/api` 的 `SupervisorClient` 引用计数租约，统一以 `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定 Supervisor；`:supervisor` 内的 `DevToolsProvider` 通过 `SupervisorClient.serviceIntent(context)` 建立 `flags=0` 的 `SupervisorConnector`；`BluetoothRuntimePermission` 等临时探活场景统一使用 `SupervisorClient.withSupervisorIfRunning`。
- 前台时整棵树进入 `top-app`，退到后台后随 FGS 回到 `foreground` 并保持双跳能力继承。在高通 WALT 调度器上，仅 `top-app` 开启 `cpu.uclamp.colocate`，处于 `foreground` 组时高频交接的 `sentry` 与 `executor` 线程大多会被限制在小核。

---

## Linux 进程显示名

各角色在独立进程内按需写入 `/proc/self/task/<pid>/comm` 与 `argv` 字节区（通过 `/proc/self/stat` 的 `arg_start`/`arg_end` 定位，保留非 UTF-8 字节，无需 root）：

- `engine` 在 `Start` 中、`sentry` 在 `Boot` 中分别经 `framework/foundation/go/proctitle` 设为 `dockerd` 与 `runsc-sandbox`，均在 Go 入口直接完成。
- `executor` 空闲时由所属 Sentry 发布 `swapper`，承载 guest 后经 NDK Binder [`IExecutor.setProcessName`](../ipc/executor-channel.md#setprocessname) 同步代表 ThreadGroup 的 `comm`。
- 改名失败只记日志。显示名不是进程身份，Manifest `EmployeeSlotN` / `:employeeN`、AMS `processName`、`EmployeeId`、`EmployeeType`、DB `name`、Binder 与死亡确认均不受影响；App 与 Supervisor 名称不变。

---

## 事务边界与 Service 协程树

```mermaid
flowchart TB
    Reserve["挂起短事务<br/>核对父进程/名字，占组件 + 出生行"] --> Bind["事务外 AMS 绑定"]
    Bind --> Host["attachHost：交付 EmployeeHost"]
    Host --> Commit["短事务条件提交 READY"]
    Bind & Host --> Fail["失败 / 取消"]
    Fail --> Stop["回收实例 / 确认死亡"]
    Stop --> Free["事务释放占用"]
```

- **短锁原则**：管理器协程 `Mutex` 只保护短时内存状态与在途任务，绝不包住 Binder、I/O、死亡等待或角色初始化；数据库挂起事务不获取管理器锁。
- **结构化并发**：`SupervisorService` 与 `EmployeeService` 继承 `LifecycleService`，以 `lifecycleScope` 为根并将后台任务切到 `Dispatchers.IO`。业务子类本身即 `LifecycleOwner`（可直接传 `this` 给 CameraX 等框架）；需要独立关闭的 `EmployeeTree`、子绑定组与 `ServiceBinding` 持显式子 `Job`，不建游离根。
- **销毁清理**：`ON_DESTROY` 取消 `lifecycleScope` 前，Service 以 `CoroutineStart.UNDISPATCHED` 进入有界清理段，在 `withContext(NonCancellable + Dispatchers.IO)` 内完成解绑、服务 `onClose()` 与终结，不阻塞主线程。

```mermaid
flowchart LR
    subgraph SupervisorProc[":supervisor 进程"]
        S["SupervisorService.lifecycleScope"] --> Startup["启动恢复"]
        S --> Manager["EmployeeManager 连接任务"] --> B1["ServiceBinding 子 Job"]
        S --> T["EmployeeTree 子 Job（常驻服务）"]
        Edge["DevToolsProvider 独立 Scope"] --> Conn["SupervisorConnector"]
        Edge --> Sess["每 CLI 会话 SupervisorJob"]
    end
    subgraph EmployeeProc["各 Employee 进程"]
        E["EmployeeService.lifecycleScope"] --> R["服务自身业务任务"]
        E --> Ch["子绑定组 Job"] --> B2["ServiceBinding 子 Job"]
    end
```

- **异步与同步分流**：阻塞、I/O、持锁或跨进程级联接口通过 [`framework/binder`](../ipc/binder.md#协程异步-binder-rpcframeworkbinder) 声明为 `@BinderService` 的 `suspend fun`，微秒级释放 Binder 线程。瞬时内存查询、监听订阅与非阻塞流建链使用同步函数；`IExecutor` 控制面由 Sentry Go 与 Executor Rust 经 NDK Binder 直连，不经 Kotlin。Room 使用 `BundledSQLiteDriver()` 挂起写事务。

---

## 身份核对边界

| 维度 | 权威来源与边界 |
|---|---|
| 角色、父进程、名字、出生配置 | Supervisor 事务创建；活进程不可重设 |
| 组件与 endpoint | `EmployeeManager` 发起的实际绑定，不接受自注册 |
| `instanceToken` | `EmployeeService` 出生时生成；辅助区分重建，不作为安全凭证 |
| `executor` PID/TID/容量 | 仅用于 Sentry 内部协商与诊断，不用于授权、认养或跨进程查杀 |
| 组件释放 | 必须等待对应 `EmployeeControl` Binder 死亡或创建终态，不靠超时猜测 |

`EmployeeId` 标识一次 Android 进程出生，与 gVisor 的 guest PID 相互独立。普通应用 UID 的权限共享与 seccomp 边界见[安全模型](../../architecture/security.md)。
