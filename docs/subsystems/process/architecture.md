# Boss / Employee 进程树与角色架构

[文档目录](../../README.md) · [生命周期与复用](lifecycle.md) · [Binder 协议](../ipc/binder.md) · [模块与 KSP](../../architecture/modules.md#ksp-的职责) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/process/` · `framework/foundation/kotlin/` · `framework/container/kotlin/` · `contracts/parcel/process/` · `runtime/sentry/kotlin/` · `runtime/executor/kotlin/`

**ASL 采用两层进程架构：`BossService` 是 `:boss` 进程中的唯一前台服务（FGS），只管理一棵通用 Employee 进程树，不认识容器、Docker 或 runsc；每个 Employee 进程通过 SPI 注册的 `RoleFactory` 承载一个固定业务角色（`engine`、`sentry`、`executor` 及可选的 `audio`、`bluetooth`、`codec`、`camera`、`display`、`tpm`），父子关系、动态 FGS 租约与生命周期策略由框架统一托管。**

```mermaid
flowchart TB
    Entry["App / DevToolsProvider / 测试"] -->|"Boss (BIND_INCLUDE_CAPABILITIES)"| Service["BossService（唯一 FGS）<br/>运行期自省 Manifest 掩码 · BossFgsController"]
    Service --> Tree["EmployeeTree<br/>父子关系 · 级联 · 命名 · 常驻与共享单例"]
    Tree --> EM["EmployeeManager<br/>出生 · 绑定 · 认养 · 死亡"]
    EM --> DB[("Room / boss.db")]
    EM -->|"BIND_INCLUDE_CAPABILITIES"| ES["EmployeeService（LifecycleService · 512 槽位）"]
    ES -->|"EmployeeHost（每 Employee 独立身份 + FGS 租约）"| Tree
    ES --> Reg["RoleFactoryRegistry<br/>SPI 只读映射"]
    Reg --> Role["固定 Role 实例<br/>engine · audio · bluetooth · codec · camera · sentry · display · tpm · executor"]
```

---

## 管理链与职责边界

| 组件 | 所在模块与职责 |
|---|---|
| `BossService` | `framework/process/runtime`；唯一 FGS，公开 `Boss` 与启动恢复后的就绪门；`:boss` 不加载 Go 或 Rust 执行端 |
| `EmployeeTree` | 进程树语义：`spawn`、`find`、`list`、`stop`；为每个 Employee 签发绑定到其 `EmployeeId` 的 `EmployeeHost`；父死级联停后代；维护命名顶层 Employee 死亡记录、常驻角色退避重启与组件压力回收 |
| `EmployeeManager` | 共同生命周期与组件池；持有各 Employee 的原管理连接，上报 Binder 死亡 |
| `BossDatabase` / `EmployeeStore` | Room + `AndroidSQLiteDriver` 挂起事务，持久化出生记录、父子关系、唯一名字、退出码与轮转槽位游标（`nextComponentCursor`）；`:boss` 经 `BossStartupTasks` 预初始化数据库 |
| `EmployeeService` | `@EmployeeProcess(count = 512, name = "employee")` 的公共基类，处理出生冻结、角色创建、`retainSelf` 保活与自终止；跨进程死亡观察复用 `DeathHandle`（幂等 `AutoCloseable` `DeathRecipient`） |
| `RoleFactoryRegistry` | 进程级懒初始化单例 `RoleFactoryRegistry.shared`（零 Hilt 依赖）：经双路 `ApkServiceLoader` 读取 SPI，维护 `RoleKey → RoleFactory` 映射并在热路径按内存 `splitSourceDirs` 指纹检查、缓存未命中或 `keys()` 枚举时按 `PackageManager` 实时刷新 |
| `DevToolsProvider` | `devtools/kotlin` 的 [CLI 接入层](../devtools/overview.md)；驻留 `:boss` 进程复用唯一 FGS 生命周期以避开 Android 14+ Cached App Freezer，代码与作用域与 Boss 严格隔离，仅经公开 `Boss`/`SentryControl` 操作容器 |
| `SentryRole` 进程内 `ProxyAssetFds.Pool` | `runtime/sentry/kotlin` 直接在 Sentry 进程内按逻辑镜像名打开 APK 内无压缩 `ZIP_STORED` EROFS 切片，经 `framework/foundation/kotlin` `ProxyAssetFds`（单 FD AppFuse `Os.pread` 代理优先 + 跨进程安全 APK/Split 指纹持久化缓存回退）向本容器及 executor 共享只读 `core.erofs`、`fonts.erofs` 与 `features/*.erofs`，遇到 `FileNotFoundException` 时经 `ProcessContext.openAssetFd` 自动刷新重试，跨 `:boss` 崩溃重启认养不受影响 |

### 前台服务通知与插件化动态 FGS 租约

`BossService` 发布唯一运行通知，资源直接随 `framework/process/runtime/src/main/res/` 提供（App 可按需经资源合并覆写），`app/base/src/main/AndroidManifest.xml` 不再声明 `BossService` 或 `meta-data`：

- 渠道与文案：`notification_channel_name`、`notification_channel_description`、`notification_title`、`notification_text`、`notification_expanded_text`
- 图标与强调色：`ic_notification_key`、`notification_color`

`framework/process/runtime` 自身清单保持纯净，仅声明 `FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_SPECIAL_USE` 与 `foregroundServiceType="specialUse"`，不含任何硬件业务权限或常量：

- **构建期聚合**：各硬件模块通过 `kt_android_module` 的 `service_fgs_types` 属性与自身 `AndroidManifest.xml` 声明所需 FGS 类型与权限（如 `runtime/audio` 声明 `microphone` + `RECORD_AUDIO`，`runtime/camera` 声明 `camera` + `CAMERA`）；`app/BUILD.bazel` 经通用规则 `bazel/rules/fgs_manifest.bzl`（`merged_fgs_manifest`）与纯清单聚合库 `feature_permissions` 将上述权限与 FGS 类型并入 `base` 清单（零拉入扩展代码/AAR），确保 6 个可选扩展拆入 Split APK 后 `BossService` 的 FGS 与设备权限完整保留，并由 `apk_audit_test` 校验闭环。
- **运行期自省与仲裁**：`BossService` 启动时通过 `PackageManager.getServiceInfo(...).foregroundServiceType` 读取最终合并掩码交由 `BossFgsController` 仲裁。业务 Role 通过 `EmployeeEnvironment.acquireForegroundService(typeMask, onRevoked): ForegroundLease?` 租借 Android 原生 `ServiceInfo.FOREGROUND_SERVICE_TYPE_*` 位掩码；`BossFgsController` 原子合并多路并发租约、监听调用方 Binder 死亡自动回收、释放后保持 5 秒降级宽限期，并在捕获 `SecurityException` / API 31+ `ForegroundServiceStartNotAllowedException` 时回滚租约并返回拒绝。Boss 重启认养触发 `attachHost` 时，框架内部 `EmployeeHostBridge` 自动重放活跃租约，若系统拒绝则回调 `onRevoked`。
- **双跳能力继承**：`:main → :boss`（`BossClient`）与 `:boss → :employeeN`（`EmployeeManager`）均携带 `Context.BIND_INCLUDE_CAPABILITIES`，确保前台 App 与 `:boss` FGS 持有的麦克风/摄像头后台访问能力向业务 Employee 透传。

CLI 启动与系统重建共用同一配置；点击通知经宿主 launcher 入口以 `NEW_TASK | SINGLE_TOP` 回到现有任务。通知权限获准后复用前台服务入口重发同一通知 ID，不重建 Employee。用户侧说明见[运行容器](../../guide/running.md#1-环境与安装)。

---

## 角色注册（`RoleFactory` 与 `Role`）

每个角色在同类内部提供公开无参的 `Factory`，标注 `@AutoService(RoleFactory::class)`（带 `@SuppressWarnings("rawtypes")` 明确 SPI 泛型擦除边界，由 `auto-service-ksp` 生成 `META-INF/services/`）。框架不维护中央角色枚举、创建 `when` 分支或 `Class.forName` 字符串反射。

```kotlin
sealed interface RoleLaunchPolicy<out Arguments : Parcelable> {
    data object OnDemand : RoleLaunchPolicy<Nothing>
    data class Persistent<Arguments : Parcelable>(val arguments: Arguments) : RoleLaunchPolicy<Arguments>
    data class SharedSingleton<Arguments : Parcelable>(
        val arguments: Arguments,
        val idleTimeout: Duration? = null,
    ) : RoleLaunchPolicy<Arguments>
}

interface RoleFactory<Arguments : Parcelable, Endpoint : Any> {
    val key: RoleKey
    val argumentsType: Class<Arguments>
    val argumentsSerializer: KSerializer<Arguments>
    val launchPolicy: RoleLaunchPolicy<Arguments> get() = RoleLaunchPolicy.OnDemand
    fun create(arguments: Arguments, environment: EmployeeEnvironment): Role<Arguments, Endpoint>
    fun asClient(binder: IBinder): Endpoint
    fun asBinder(endpoint: Endpoint, scope: CoroutineScope): IBinder
}

abstract class Role<Arguments : Parcelable, Endpoint : Any>(
    protected val arguments: Arguments,
    protected val environment: EmployeeEnvironment,
) {
    protected val context: Context get() = environment.context
    protected val applicationContext: Context get() = context.applicationContext
    protected val scope: CoroutineScope get() = environment.scope

    abstract val endpoint: Endpoint
    open val retainSelf: Boolean get() = false
    open val isIdle: Boolean get() = false
    open suspend fun bound() {}
    open suspend fun attachHost(host: EmployeeHost) {}
    open suspend fun children(): List<EmployeeRef> = emptyList()
    open suspend fun trim() {}
    abstract suspend fun close()
}
```

| 成员 | 调用时机与语义 | 默认 |
|---|---|---|
| `launchPolicy` | `OnDemand`（按需多实例）、`Persistent`（Boss 常驻并退避重启）或 `SharedSingleton`（按需单实例，支持空闲超时退出与组件压力回收） | `OnDemand` |
| `retainSelf` | 创建后、`bound()` 前由 `EmployeeService` 建立自身保活绑定，持续至 `Role.close()` 完成 | `false` |
| `isIdle` | 供 `EmployeeService` 驱动 `SharedSingleton` 的 `idleTimeout` 自动退出及 `trim()` 回收（变更时调用 `environment.notifyIdleStateChanged()`） | `false` |
| `attachHost` | 创建后 READY 前，以及 Boss 重启认养时再次调用，交付新 `EmployeeHost`（FGS 租约重放由 `EmployeeService` 自动托管） | 不保存 |
| `children` | Boss 认养时返回本 Employee 自行绑定的子进程 `EmployeeRef` | 空列表 |
| `trim` | 512 个组件槽位耗尽时释放可重建子进程（Sentry 据此退役空闲 executor；空闲 `SharedSingleton` 自动退出） | 空实现 |

### 角色清单与参数边界

| 角色 | 策略与父进程 | 保活 | 出生参数 | 资源引导与业务能力 |
|---|---|---|---|---|
| `engine`（可选） | `Persistent`（无父进程，名 `engine`） | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 首次 `attachHost` 启动 `dockerd` + embedded `containerd`；经 `EmployeeHost.spawn` 为每个 task 创建 `sentry` |
| `audio`（可选） | `SharedSingleton`（无父进程） | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 按需启动全局嵌入式 PulseAudio 17.0 + Oboe 输出（`asl_output`）与按需采集（`asl_input`，租借 `microphone` FGS），见[音频子系统](../media/audio.md) |
| `bluetooth`（可选） | `SharedSingleton`（无父进程） | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 全局按需蓝牙桥接（gRPC-over-UDS `<dataDir>/run/bluetooth/bt.sock`），见[虚拟蓝牙](../devices/bluetooth.md) |
| `codec`（可选） | `SharedSingleton(idleTimeout=60s)`（无父进程） | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | 独立硬件视频编解码服务（`<dataDir>/run/codec/video`，Java `MediaCodec` 解码 + Rust NDK `AMediaCodec` 编码 + 持久 AHB 池），见[视频编解码](../media/codec.md) |
| `camera`（可选） | `SharedSingleton(idleTimeout=60s)`（无父进程） | `retainSelf=true` | `EmptyArgument`（`contracts/parcel/process`） | CameraX 1.7.0 摄像头采集服务（`<dataDir>/run/camera/camera`，CPU `memfd` + 硬件 AHB 零拷贝，租借 `camera` FGS），见[摄像头子系统](../media/camera.md) |
| `sentry` | `OnDemand`（`engine` 或无） | `retainSelf=true` | `SentryArguments`（`contracts/parcel/hosted`：`containerId`、`specJson`、`rootfs`、可选 `bundlePath`） | `SentryControl.initialize` 启动 Go Kernel 与同进程 decorfs；经 `EmployeeHost.spawn` / `ensureSingleton` 管理 `executor`、`display`、`tpm` 与共享单例 |
| `display`（可选，`split_display`） | `OnDemand`（`sentry` 子进程 `display:<containerId>`） | `retainSelf=true` | `DisplayArguments`（`runtime/display/kotlin/server`：`containerId`、可选 `vulkanDriverPath`） | `bound` 启动硬件 EGL/Vulkan 探测、多线程 Kumquat GPU、独占虚拟 DRM/KMS 服务、`ImportedAhbStore`、`evdev` 输入集线器、`AgentBridge` 与 `AChoreographer` VSYNC 呈现，见[显示架构](../display/architecture.md) |
| `tpm`（可选，`split_tpm`） | `OnDemand`（`sentry` 子进程 `tpm:<containerId>`） | `retainSelf=true` | `TpmArguments`（`runtime/tpm/kotlin`：`containerId`、可选 `slotName`） | 每容器虚拟 TPM 2.0 服务（`libtpms`），见[虚拟 TPM](../devices/tpm.md) |
| `executor` | `OnDemand`（`sentry` 子进程） | `retainSelf=false` | `ExecutorArguments`（`contracts/parcel/hosted`：`nativeThreads`） | 构造 NDK Binder `IExecutor`；由父 Sentry 经 `attach` 交付 `ExecutorBootstrap` 与共享/控制/信号 FD，不调用 `EmployeeHost` |

出生参数只包含不可变值对象，不携带 FD、Binder 或原生堆指针；资源在专用引导方法交付。`EmployeeStore` 使用各 `RoleFactory.argumentsSerializer` 将出生参数持久化为 JSON（`Parcelable` 仅用于 IPC），schema 与 `BOOT_COUNT` 见[存储布局与数据库](../../architecture/storage-layout.md#bossdb事务与-employee-出生记录)。

- **1:1 不可变角色绑定**：每个活 Employee 只固定绑定一个 `Role`，同组件的后续绑定返回原 `EmployeeControl`/`Role` 引用，不同出生参数不能重设活实例；`EmployeeTree.recover()` 在解码持久化出生参数前先经 `EmployeeStore.purgeUnknownRoles()` 清理已卸载可选 Split 残留的未知 `RoleKey` 行，避免 `:boss` 启动崩环。
- **双路 SPI 发现、热刷新与 `ContainerDriver` 契约**：`RoleFactoryRegistry` 仅缓存无状态 `Factory`（不预启动任何角色）。在 `isolatedSplits="false"` 下，`ApkServiceLoader` 同时合并 `META-INF/services/<fqcn>`（`base` / 全量单包 / JVM 测试）与各 Split 独占的 `assets/asl-services/<module>/<fqcn>`（按模块名排序并按实现类名去重后再解析构造器与实例化），兼顾 `adb install-multiple` 与 `bundletool --mode=universal` 融合包；`RoleFactoryRegistry`、`RuntimePermissionRegistry`、`FeatureHiltBridge` 与 `framework/container/kotlin:driver` 的 `ContainerDriverRegistry`（同目标承载 `ContainerDriver`/`DriverPlan`/`Singleton*`/`HostFontImage`/`HostFontImageRegistry`，按显式特性注解映射表校验并在缺失扩展时抛出 `framework/foundation/kotlin` 的 `FeatureNotInstalledException`）统一复用 `SplitServiceCache<T>` 按 `splitSourceDirs` 指纹刷新；release 混淆规则保留 `RoleFactory`、`ContainerDriver` 与 `FeatureHiltContributor` 接口及提供者无参构造器。

---

## 进程树

| 规则 | 契约 |
|---|---|
| 父子关系 | `employees.parent` 记录创建者。顶层 Employee 由 `Boss.spawn` 创建；子 Employee 由父进程的 `EmployeeHost.spawn` 创建（父进程不在世时拒绝），`EmployeeHost` 对象本身即调用者身份 |
| 级联回收 | 停止任意 Employee 前先递归停止其全部后代；父进程意外死亡时 Boss 停止其后代。`executor` 与 `display` 不超过所属 `sentry`，`engine` 的 `sentry` 不超过 `engine` |
| 全局唯一名 | 顶层 Employee 与子 Employee（如 `display:<containerId>`）均可命名，名字全局唯一；同名记录存在时 `spawn` 报错 |
| 死亡记录 | 命名的非常驻顶层 Employee 意外死亡后，记录保留为 `DEAD` 与退出码（未经 `exited` 报告时记 `137`），直至 `stopEmployee` 删除；主动停止或未命名 Employee 死亡直接删记录 |
| 常驻与共享单例角色 | `Persistent` 角色（`engine`）意外死亡后从 `1 s` 起翻倍退避重启，上限 `60 s`；连续存活满 `60 s` 后退避重置。`SharedSingleton` 角色（`audio`、`bluetooth`、`codec`、`camera`）经 `ensureSingleton` 按需拉起或自愈，支持 `trim()` 空闲回收与可选 `idleTimeout` 自动退出 |
| 组件压力 | 512 个槽位耗尽时并发调用所有 `READY` Employee 的 `EmployeeControl.trim()`，等待槽位释放（上限 `20 s`）后重试一次申请；不终止活跃 guest |

### 管理接口速览

| 接口 | 调用方 → 接收方 | 核心方法（详见 [Binder 协议](../ipc/binder.md)） |
|---|---|---|
| `Boss` | App / DevToolsProvider / 测试 → Boss | `spawn`、`find`、`listEmployees`、`stopEmployee` |
| `EmployeeHost` | Employee → Boss（每 Employee 独立对象） | `spawn`、`ensureSingleton`、`stop`、`exited`、`acquireForegroundService`、`releaseForegroundService` |
| `EmployeeControl` | Boss → `EmployeeService` | `connect`、`attachHost`、`children`、`trim`、`@Oneway stop(expectedId)` |

### 调度组

Android 按进程状态将进程放入 `/proc/<PID>/cpuset` 与 cpu cgroup。服务进程从 `BIND_IMPORTANT` 绑定方继承调度组，无此标志时最高仅到 `foreground`。Boss 以 `BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定所有 Employee，客户端主进程由 `framework/process/runtime` 提供的进程级单例 `object BossClient` 经引用计数租约统一以 `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定 Boss（对比 `:boss` 内 `DevToolsProvider` 的 `flags=0` `BossConnector`）：前台时整棵树进入 `top-app`，退到后台后随 FGS 回到 `foreground` 并保持双跳能力继承。在高通 WALT 调度器上，只有 `top-app` 开启 `cpu.uclamp.colocate`，`foreground` 组内短时高频交接的 `sentry` 与 `executor` 线程大多会被限制在小核。

---

## Linux 进程显示名

各角色在独立进程内按需写入 `/proc/self/task/<pid>/comm` 与原 `argv` 字节区（由 `/proc/self/stat` 的 `arg_start`/`arg_end` 定位，保留非 UTF-8 字节，无需 root）：

- `engine` 在 `Start` 中、`sentry` 在 `Boot` 中分别经 `framework/foundation/go/proctitle` 设为 `dockerd` 与 `runsc-sandbox`（均在 Go 入口直接设置，不经 Kotlin）。
- `executor` 空闲时由所属 Sentry 发布 `swapper`，承载 guest 后经 NDK Binder [`IExecutor.setProcessName`](../ipc/executor-channel.md#setprocessname) 同步代表 ThreadGroup 的 `comm`。
- 改名失败只记日志；显示名不是进程身份，Manifest `employeeN`、AMS `processName`、`EmployeeId`、`RoleKey`、DB `name`、原 Binder 与死亡确认均不受影响。App 与 Boss 名称不变。

---

## 事务边界与 Service 协程树

```mermaid
flowchart TB
    Reserve["挂起短事务<br/>核对父进程/名字，占组件 + 出生行"] --> Bind["事务外 AMS 绑定"]
    Bind --> Host["attachHost：交付 EmployeeHost"]
    Host --> Commit["短事务条件提交 READY"]
    Bind & Host --> Fail["失败 / 取消"]
    Fail --> Stop["回收原实例 / 确认死亡"]
    Stop --> Free["事务释放占用"]
```

- **短锁原则**：管理器协程 `Mutex` 只保护短时内存状态与进行中任务，绝不包住 Binder、I/O、死亡等待或角色初始化；数据库挂起事务不获取管理器锁。
- **结构化并发**：`BossService` 与 `EmployeeService` 继承官方 `androidx.lifecycle.LifecycleService`，以各自 `lifecycleScope` 为根（后台工作切换到 `Dispatchers.IO` 并沿用同一父 `Job`），并通过 `EmployeeEnvironment.lifecycleOwner` 向需要 `LifecycleOwner` 的角色（如 `CameraRole` 的 CameraX）直接暴露宿主生命周期。`EmployeeManager` 直接复用父 Scope 与 `Job`；需要独立关闭的 `EmployeeTree`、子绑定组与单条 `ServiceBinding` 持显式挂在父 `Job` 下的子 `Job`，不建游离根。
- **销毁清理**：`ON_DESTROY` 取消 `lifecycleScope` 前，Service 以 `CoroutineStart.UNDISPATCHED` 进入有界清理段，并在 `withContext(NonCancellable + Dispatchers.IO)` 内完成解绑、角色关闭与终结，不阻塞主线程。

```mermaid
flowchart LR
    subgraph BossProc[":boss 进程"]
        S["BossService.lifecycleScope"] --> Startup["启动恢复"]
        S --> Manager["EmployeeManager 连接任务"] --> B1["ServiceBinding 子 Job"]
        S --> T["EmployeeTree 子 Job（常驻角色）"]
        Edge["DevToolsProvider 独立 Scope"] --> Conn["BossConnector"]
        Edge --> Sess["每 CLI 会话 SupervisorJob"]
    end
    subgraph EmployeeProc["各 Employee 进程"]
        E["EmployeeService.lifecycleScope"] --> R["Role 任务"]
        E --> Ch["子绑定组 Job"] --> B2["ServiceBinding 子 Job"]
    end
```

- **异步与同步分流**：阻塞、I/O、持锁或跨进程级联的接口统一通过 [`framework/binder`](../ipc/binder.md#协程异步-binder-rpcframeworkbinder) 声明为 `@BinderService` 的 `suspend fun`，由 KSP 生成的 `BinderRpcStub` 派发至业务 `scope`（零 `runBlocking`，微秒级释放 Binder 线程，客户端单例 `BinderReplyRouter` 维持 O(1) `BinderProxy`）；仅瞬时内存查询、监听订阅与非阻塞流建链使用同步函数（`IExecutor` 的 `attach`/`createThread`/`filesUpdated` 及 `oneway setProcessName`/`setProcessPriority` 由 Sentry Go 与 Executor Rust 经 NDK Binder 直连，不经 Kotlin）。Room 采用 `sqlite-framework` 的 `AndroidSQLiteDriver` 与挂起写事务。

---

## 身份核对边界

| 维度 | 权威来源与边界 |
|---|---|
| 角色、父进程、名字、出生配置 | Boss 事务创建；活进程不可重设 |
| 组件与 endpoint | `EmployeeManager` 发起的实际绑定，不接受自注册 |
| `instanceToken` | `EmployeeService` 出生时生成；辅助区分重建，不作为安全凭证 |
| `executor` PID/TID/容量 | 仅用于 Sentry 内部协商与诊断，不用于授权、认养或跨进程查杀 |
| 组件释放 | 必须等待原 `EmployeeControl` Binder 死亡或创建终态，不靠超时猜测 |

`EmployeeId` 标识一次 Android 进程出生，与 gVisor 的 guest PID 相互独立。普通应用 UID 的权限共享与 seccomp 边界见[安全模型](../../architecture/security.md)。
