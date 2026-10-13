# RoleFactory 与固定角色

[文档目录](../README.md)

**ServiceLoader加载RoleFactory接口的实现；Factory缓存为只读目录，按需创建真正的Role。Role持有Context、参数、协程作用域和业务资源。**

```mermaid
flowchart LR
    S["SentryRole.Factory"] --> A["@AutoService(RoleFactory::class)"]
    G["GoferRole.Factory"] --> A
    E["ExecutorRole.Factory"] --> A
    GPU["后续GpuRole.Factory"] --> A
    A --> Gen["Google AutoService / kapt"]
    Gen --> SPI["META-INF/services/<RoleFactory全名>"]
    SPI --> Loader["ServiceLoader：一次加载全部Factory"]
    Loader --> Map["RoleFactoryRegistry<br/>RoleKey → Factory"]
```

Factory是公开无参的具体类，RoleFactory是接口。Factory只含稳定元数据与创建/接口适配逻辑，不保存Context、当前Worker或native资源。Google处理器生成SPI配置，框架不维护注册名单。[AutoService](https://github.com/google/auto/tree/main/service)、[ServiceLoader](https://docs.oracle.com/en/java/javase/17/docs/api/java.base/java/util/ServiceLoader.html)

Factory 的泛型参数保持类型安全；SPI 注解的类字面量本身会擦除泛型。仅在提供者 Factory 上用 Java 的 `@SuppressWarnings("rawtypes")` 明确这一边界，保留 AutoService 其余实现校验；该精确处理由[上游处理器](https://github.com/google/auto/blob/auto-service-1.1.1/service/processor/src/main/java/com/google/auto/service/processor/AutoServiceProcessor.java#L229)定义。

## 类型与职责

| 类型 | 职责 |
|---|---|
| RoleFactory<Arguments, Endpoint> | 声明RoleKey、参数类型及KSerializer，创建Role，将业务Binder适配为专属AIDL |
| Role<Arguments, Endpoint> | 一个Worker的真实运行角色；持有参数/Context/作用域，提供endpoint与挂起生命周期 |
| RoleFactoryRegistry | 显式APK ClassLoader枚举全部Factory，建立按RoleKey和Factory类型查询的只读map |
| WorkerEnvironment | 当前Worker的Context、固定出生信息、父协程作用域、自终止动作 |
| WorkerService / WorkerManager | 公共出生、绑定、认养与回收，按Factory创建一个固定Role |

目标契约：

```kotlin
interface RoleFactory<Arguments : Parcelable, Endpoint : IInterface> {
    val key: RoleKey
    val argumentsType: Class<Arguments>
    val argumentsSerializer: KSerializer<Arguments>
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
    open suspend fun bound() {}
    abstract suspend fun close()
}
```

SentryRole可直接使用带Arguments/WorkerEnvironment的构造器。其内部公开、非inner的Factory标注AutoService并实现RoleFactory；create普通调用SentryRole(arguments, environment)，不反射构造Role。Arguments、Factory、业务Binder与专用实现都留在SentryRole同名文件的类内部。

Role不再承担无参提供者/工厂职责，不保留Role.Runtime层。运行中的Role可通过Context访问Android能力，并按业务需要使用Room、SQLite或其他存储；框架既不强制数据库依赖，也不禁止它。

## 角色与资源引导

| 角色 | 出生参数 | 资源引导 |
|---|---|---|
| sentry | containerId、specJson | ISentryHost，Go Kernel；文件系统目标由 Context 提供目录给 FileBackend |
| gofer | 固定所属sentry | attachMounts交付原LISAFS源；Context 提供文件后端目录 |
| executor | 所属sentry、nativeThreads | 原ExecutorBootstrap与共享/control FD |
| 后续gpu | 由自己的Arguments定义 | 专属AIDL/资源，存储按业务需要 |

## 创建与固定身份

```mermaid
sequenceDiagram
    participant L as 初始化任务
    participant R as RoleFactoryRegistry
    participant W as WorkerService
    participant F as 选定Factory
    participant Role as 实际Role
    L->>R: ServiceLoader加载全部Factory，发布只读map
    W->>R: 固定WorkerLaunch.roleKey查Factory
    R-->>W: 已缓存Factory
    W->>F: create(该角色参数, WorkerEnvironment)
    F-->>W: 新Role(Context/参数/作用域)
    W->>Role: bound / 业务资源引导
    Role-->>W: 专属业务Binder
    W->>Role: 生命周期结束时close
```

枚举在初始化后台完成，Factory构造不装Go/Rust、不创建角色实例或连接。WorkerService在IO协程中创建选定Role，native初始化保留角色专用initialize/attach边界。Mutex只保护短时状态，不包住创建、Binder、I/O或关闭。

每个Worker只保留一个Role；角色Key、参数与所有者固定。Supervisor认养接回原Role/Binder，不创建新角色替代；stub复用也保留原Role、连接和线程。关闭先完成角色清理，再取消所属作用域。

同组件的后续绑定返回原 IWorker/Role 引用；不同出生参数不能重设活实例。Android 绑定语义见[公开 SDK 文档](https://developer.android.com/develop/background-work/services/bound-services)。

Factory注册目录可在同进程内共享，Role不能在Worker之间共享。注册表不保存实际Role，不缓存它的Context或资源，不因扫描到新Factory就预启动该角色。

## 类型明确的参数与接口

```mermaid
flowchart LR
    Call["调用者：类型明确的Factory + Arguments"] --> Launch["WorkerLaunch<br/>ID / RoleKey / Parcelable值参数"]
    Launch --> Common["IWorker / WorkerConnection"]
    Common --> Adapter["选定Factory.asInterface"]
    Adapter --> Typed["ISentry / IGofer / IExecutor / 后续专属接口"]
```

共同WorkerLaunch/Connection不增加每种角色的sealed分支。参数由角色自己的类型定义，只包含不可变值；FD/Binder/原生指针在专用资源引导方法交付。创建边界核对参数类型，业务热路径不重复扫描注册表。

RoleKey由Factory声明，稳定且不依赖混淆类名。重复Key或加载失败明确报错，不按枚举顺序选第一个。源码中的容器业务可以引用自己使用的Factory类型；共同Worker框架没有角色枚举或创建when，也不按请求字符串Class.forName加载类。

业务Binder仍为标准Android接口传输，Factory适配后上层持有专属AIDL类型；不提供裸Binder通用execute/JSON命令总线。native systrap/D-Bus协议不变。

## 存储与自动接入

Supervisor 通过 WorkerStore 保存公共出生记录，用 Factory 的 KSerializer 编解码不可变参数。Parcelable 仅用于 IPC；JSON、schema 与 BOOT_COUNT 见[数据库](../storage/database.md#worker-出生记录)。Role 自己的业务存储按功能设计。

```mermaid
flowchart LR
    New["实现新Role / 自己的Arguments和业务"] --> Factory["同类内部公开无参Factory<br/>实现RoleFactory并标注AutoService"]
    Factory --> SPI["编译生成并打包SPI"]
    SPI --> Registry["自动进入Factory map"]
    Registry --> Life["直接使用共同Worker生命周期"]
```

新增角色不修改中央枚举、注册名单、参数/endpoint联合或数据库角色恢复分派；不假设GPU需要Room表。当前容器关系及一个sentry对应一个gofer的规则由Supervisor业务层维护，不成为注册条件。

## 构建、性能与验收

Google auto-service/auto-service-annotations保持；Android采用AGP官方legacy-kapt，JVM处理器保持原kapt。Room KSP和普通Service组件生成各自独立。生成标准META-INF/services元数据，不手写第二份SPI文件。[AGP兼容说明](https://developer.android.com/build/migrate-to-built-in-kotlin)

各Factory可以是角色类内部的公开非inner嵌套类；release使用精确RoleFactory提供者及无参构造器规则，验证SPI合并/混淆。普通Role由Factory正常调用构造器，不要求无参，也不要求提供者keep规则。

ServiceLoader使用API26可用的load/iterator、显式APK ClassLoader；一次单线程枚举完成后共享只读map，不共享可变ServiceLoader迭代器。后续按需查map，guest执行/stub借还/native缓存访问不做发现或反射创建。

验收：新增不使用DB的测试Role及其Factory后即可发现/启动/停止/恢复；另验证可使用Context/业务DB的角色、公开嵌套Factory、重复ID、参数错配、并发初始化、角色不共享、枚举不装native、取消/关闭、release SPI打包与冷启动成本。
