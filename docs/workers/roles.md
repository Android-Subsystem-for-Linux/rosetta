# RoleFactory 与固定角色

[文档目录](../README.md) · [管理链](management.md) · [生命周期](lifecycle.md) · [模块与 KSP](../architecture/modules.md#ksp-的职责) · [术语表](../guide/glossary.md)

**RoleFactoryRegistry 每进程加载一次 RoleFactory，并缓存为只读目录。Factory 按需创建持有 Context、参数、协程作用域和业务资源的 Role。**

Role 是固定在一个 Worker 进程中的职责实现，由 Factory 创建。注册表根据构建时生成的 SPI 注册信息发现 Factory。KSP 另行生成可供 Android 启动的 Service 组件。

```mermaid
flowchart TB
    S["SentryRole.Factory"] --> A["@AutoService(RoleFactory::class)"]
    E["ExecutorRole.Factory"] --> A
    En["EngineRole.Factory"] --> A
    A --> Gen["AutoService / KSP"]
    Gen --> SPI["META-INF/services/<RoleFactory全名>"]
    SPI --> Loader["ApkServiceLoader"]
    Loader --> Map["RoleFactoryRegistry<br/>RoleKey → Factory"]
```

Factory 是公开无参的具体类，RoleFactory 是接口。Factory 只含稳定元数据与创建/接口适配逻辑，不保存 Context、当前 Worker 或 native 资源。Google 处理器生成 SPI 配置，框架不维护注册名单。[AutoService](https://github.com/google/auto/tree/main/service)、[ServiceLoader](https://docs.oracle.com/en/java/javase/17/docs/api/java.base/java/util/ServiceLoader.html)

Factory 的泛型参数保持类型安全；SPI 注解的类字面量本身会擦除泛型。仅在提供者 Factory 上用 Java 的 `@SuppressWarnings("rawtypes")` 明确这一边界，保留 AutoService 其余实现校验；该精确处理由[上游处理器](https://github.com/google/auto/blob/auto-service-1.1.1/service/processor/src/main/java/com/google/auto/service/processor/AutoServiceProcessor.java#L229)定义。

## 类型与职责

| 类型 | 职责 |
|---|---|
| RoleFactory<Arguments, Endpoint> | 声明 RoleKey、参数类型及 KSerializer，创建 Role，将业务 Binder 适配为专属 AIDL；常驻角色另外声明 `persistentArguments` |
| Role<Arguments, Endpoint> | 一个 Worker 的真实运行角色；持有参数/Context/作用域，提供 endpoint、挂起生命周期，并通过 `extensions()` 自主选择要启用的扩展 |
| RoleFactoryRegistry | 从 APK 发现 Factory，用接口的 ClassLoader 加载，建立按 RoleKey 和 Factory 类型查询的只读 map |
| ExtensionFactory<Arguments> / Extension<Arguments> | Worker 进程内的扩展层，通过 `@AutoService(ExtensionFactory::class)` 注册、由 `ExtensionFactoryRegistry` 发现；每个激活扩展持挂在 Worker 下的独立子作用域，由 `WorkerService` 按序打开并在 `Role.close` 后逆序关闭 |
| ExtensionRequest / ExtensionEnvironment | Role 选用扩展的声明（`ExtensionKey`、参数与 `optional` 标记）及 Worker 交付给扩展的运行环境 |
| WorkerEnvironment | 当前 Worker 的 Context、固定出生信息、父协程作用域、自终止动作 |
| WorkerService / WorkerManager | 公共出生、绑定、认养与回收，按 Factory 创建一个固定 Role 并统一托管其选用的扩展与自身保活 |

接口：

```kotlin
interface RoleFactory<Arguments : Parcelable, Endpoint : IInterface> {
    val key: RoleKey
    val argumentsType: Class<Arguments>
    val argumentsSerializer: KSerializer<Arguments>
    val persistentArguments: Arguments? get() = null
    fun create(
        arguments: Arguments,
        environment: WorkerEnvironment,
    ): Role<Arguments, Endpoint>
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
    open fun extensions(): List<ExtensionRequest> = emptyList()
    open suspend fun bound() {}
    open suspend fun attachHost(host: IWorkerHost) {}
    open suspend fun children(): List<WorkerRef> = emptyList()
    open suspend fun trim() {}
    abstract suspend fun close()
}

interface ExtensionFactory<Arguments : Any> {
    val key: ExtensionKey
    val argumentsType: Class<Arguments>
    fun create(
        arguments: Arguments,
        environment: ExtensionEnvironment,
    ): Extension<Arguments>
}

abstract class Extension<Arguments : Any>(
    protected val arguments: Arguments,
    protected val environment: ExtensionEnvironment,
) {
    open suspend fun bound() {}
    abstract suspend fun close()
}
```

| 方法 | 调用时机 | 默认 |
|---|---|---|
| `retainSelf` | 创建后、`bound` 之前由 `WorkerService` 持有自身保活，直到 `Role` 与扩展全部关闭 | `false` |
| `extensions` | `Role.bound` 之后由 `WorkerService` 解析并按序打开所选扩展；`optional = true` 在 APK 未打包该扩展时跳过 | 空列表 |
| `attachHost` | 创建后、READY 之前；Supervisor 重启认养时再次调用，交付新的 host | 不保存 |
| `children` | Supervisor 认养时列出本 Worker 绑定的子进程 | 无子进程 |
| `trim` | Worker 组件用尽时；释放可以重建的子进程 | 不做事 |

`persistentArguments` 非空的角色由 Supervisor 保持一个以 RoleKey 命名的顶层实例，见[进程树](management.md#进程树)。

SentryRole 可直接使用带 Arguments/WorkerEnvironment 的构造器。其内部公开、非 inner 的 Factory 标注 AutoService 并实现 RoleFactory；create 普通调用 SentryRole(arguments, environment)，不反射构造 Role。Arguments、Factory、业务 Binder 与专用实现都留在 SentryRole 同名文件的类内部。

运行中的 Role 可通过 Context 访问 Android 能力，并按业务需要使用 Room、SQLite 或其他存储；框架既不强制数据库依赖，也不禁止它。

## 角色与资源引导

| 角色 | 出生参数 | 资源引导 |
|---|---|---|
| engine | 无（常驻） | 首次 `attachHost` 时启动 dockerd 与 containerd |
| sentry | containerId、specJson、rootfs，runsc 容器另有 bundlePath | `ISentry.initialize` 启动 Go Kernel；文件系统由 Context 提供目录给 decorfs |
| executor | nativeThreads | 原 ExecutorBootstrap 与共享/control FD，由父 Sentry 经 `IExecutor.attach` 交付 |
| 自定义角色（扩展方式） | 由自己的 Arguments 定义 | 专属 AIDL/资源，存储按业务需要 |

## Linux 进程显示名

engine 在 `Start` 里设置 `dockerd`，sentry 在 `Boot` 里设置上游使用的 `runsc-sandbox`，executor 出生为空闲态、由所属 Sentry 发布 `swapper`。活动 executor 后续由所属 Sentry 通过 [SetProcessName](../ipc/executor-control.md#setprocessname) 同步 guest 的 leader comm。

ProcessTitle 在各自进程内用 cgo 或 Rust 修改 `/proc/self/task/<pid>/comm` 及原 argv 字节区（由 `/proc/self/stat` 的 arg_start/arg_end 定位），保留非 UTF-8 字节，不请求 root 或新增权限。engine 与 sentry 用自己的 Go 入口，不经过 Kotlin；executor 由 shim 的 Rust 控制服务处理 D-Bus 请求。改名失败记录错误；名称不是进程身份。Manifest 的 workerN、AMS processName、WorkerId、RoleKey、数据库 name、原 Binder 与死亡确认保持不变。App 与 Supervisor 的名称不变。

## 创建与固定身份

```mermaid
sequenceDiagram
    participant W as WorkerService
    participant R as RoleFactoryRegistry
    participant F as 选定Factory
    participant Role as 实际Role
    W->>R: 固定 WorkerLaunch.role 查 Factory
    R->>R: 首次加载时读取 SPI 并构造 Factory<br/>发布只读 map
    R-->>W: 已缓存Factory
    W->>F: create(该角色参数, WorkerEnvironment)
    F-->>W: 新Role(Context/参数/作用域)
    W->>Role: bound / 业务资源引导
    Role-->>W: 专属业务Binder
    W->>Role: 生命周期结束时close
```

枚举在初始化后台完成，Factory 构造不装 Go/Rust、不创建角色实例或连接。WorkerService 在 IO 协程中创建选定 Role，native 初始化保留角色专用 initialize/attach 边界。Mutex 只保护短时状态，不包住创建、Binder、I/O 或关闭。

每个 Worker 只保留一个 Role；角色 Key、参数与所有者固定。Supervisor 认养接回原 Role/Binder，不创建新角色替代；stub 复用也保留原 Role、连接和线程。关闭先完成角色清理，再取消所属作用域。

同组件的后续绑定返回原 IWorker/Role 引用；不同出生参数不能重设活实例。Android 绑定语义见[公开 SDK 文档](https://developer.android.com/develop/background-work/services/bound-services)。

Factory 注册目录可在同进程内共享，Role 不能在 Worker 之间共享。注册表不保存实际 Role，不缓存它的 Context 或资源，不因扫描到新 Factory 就预启动该角色。

## 类型明确的参数与接口

```mermaid
flowchart TB
    Call["调用者：类型明确的Factory + Arguments"] --> Launch["WorkerLaunch<br/>ID / RoleKey / Parcelable值参数"]
    Launch --> Common["IWorker / WorkerConnection"]
    Common --> Adapter["选定Factory.asInterface"]
    Adapter --> Typed["ISentry / IExecutor / 后续专属接口"]
```

共同 WorkerLaunch/Connection 不增加每种角色的 sealed 分支。参数由角色自己的类型定义，只包含不可变值；FD/Binder 在专用资源引导方法交付，原生堆指针不跨 Binder 传递。创建边界核对参数类型，业务热路径不重复扫描注册表。

RoleKey 由 Factory 声明，稳定且不依赖混淆类名。重复 Key 或加载失败明确报错，不按枚举顺序选第一个。源码中的容器业务可以引用自己使用的 Factory 类型；共同 Worker 框架没有角色枚举或创建 when，也不按请求字符串 Class.forName 加载类。

业务 Binder 仍为标准 Android 接口传输，Factory 适配后上层持有专属 AIDL 类型；不提供裸 Binder 通用 execute/JSON 命令总线。native systrap/D-Bus 协议不变。

## 存储与自动接入

Supervisor 通过 WorkerStore 保存公共出生记录，用 Factory 的 KSerializer 编解码不可变参数。Parcelable 仅用于 IPC；JSON、schema 与 BOOT_COUNT 见[数据库](../storage/database.md#supervisordb事务与-worker-出生记录)。Role 自己的业务存储按功能设计。

```mermaid
flowchart TB
    New["实现新Role / 自己的Arguments和业务"] --> Factory["同类内部公开无参Factory<br/>实现RoleFactory并标注AutoService"]
    Factory --> SPI["编译生成并打包SPI"]
    SPI --> Registry["自动进入Factory map"]
    Registry --> Life["直接使用共同Worker生命周期"]
```

新增角色不修改中央枚举、注册名单、参数/endpoint 联合或数据库角色恢复分派，也不要求 Room 表。父子关系由创建者经 `IWorkerHost.spawn` 建立，不是注册条件。

## 构建边界

`@AutoService` 由 KSP 处理器（auto-service-ksp）生成标准 META-INF/services 元数据，不手写第二份 SPI 文件；它与 Room、普通 Service 组件生成同在 KSP 上，各自独立。release 只为 `RoleFactory` 与 `ExtensionFactory` 的提供者及其无参构造器保留混淆规则；普通 Role 与 Extension 由各自的 Factory 直接构造，不需要 keep 规则。

通用 `ApkServiceLoader` 接收 Context、服务类型和可选的 ClassLoader，返回服务实例。服务由应用 ClassLoader 加载且只有一个 APK 时，优先用 `AssetManager.openNonAsset(String)` 流式读取 APK 根目录的 SPI 配置，压缩条目由 AssetManager 解压。系统限制该接口、读取或解析失败时，使用同一 ClassLoader 交给系统 `ServiceLoader`。带 split 的安装或其他 ClassLoader 也走系统 `ServiceLoader`，以枚举完整的配置。快路径先解析全部构造器，再创建服务实例。角色注册表在进程内发布只读 map。验收项见[测试](../testing/overview.md#worker-与空闲-stub)。
