# Worker 角色与启动

[Factory框架](worker-role-framework.md) · [AIDL](aidl-architecture.md) · [模块](module-layout.md) · [记录](process-records.md)

**一个WorkerService、一个WorkerManager。ServiceLoader自动加载RoleFactory提供者，缓存后按需创建一个真实Role。**

```mermaid
flowchart LR
    SPI["@AutoService(RoleFactory::class) / ServiceLoader"] --> R["RoleFactoryRegistry<br/>全部Factory只读map"]
    L["固定WorkerLaunch"] --> W["WorkerService"]
    R --> W
    W --> F["选定Factory.create"]
    F --> Role["Role(Context / 参数 / 作用域)"]
    Role --> B["专属Binder / 业务资源"]
```

| 类型 | 职责 |
|---|---|
| WorkerId | 一次Android进程出生，不同于guest PID |
| RoleKey | Factory声明的稳定角色ID，无中央枚举 |
| WorkerLaunch | 共同Parcelable，ID/RoleKey/该角色不可变参数 |
| RoleFactory | 无状态接口实现，公开无参；创建Role与适配业务Binder |
| Role | 真实Android运行角色，带Context/参数/作用域；可按业务需要使用DB |
| RoleFactoryRegistry | 初始化枚举全部Factory并建立只读索引，按需查找 |
| WorkerService / Manager | 共同生命周期与512组件池，存储由Supervisor负责 |

```mermaid
stateDiagram-v2
    [*] --> Fixed: 冻结WorkerLaunch
    Fixed --> Selected: map取得Factory
    Selected --> Connected: 创建一个Role / 固定endpoint
    Connected --> Running: 专属资源引导完成
    Running --> Running: 接回原实例 / 原executor复用
    Running --> Dead: 挂起关闭Role，退出进程
    Dead --> [*]
```

同组件后续绑定返回原IWorker/Role引用；固定身份跨整个进程寿命。恢复接回原Binder，不创建新Role冒充原实例。[绑定规则](https://developer.android.com/develop/background-work/services/bound-services)

| 角色 | 出生参数 | 资源引导 |
|---|---|---|
| sentry | containerId、specJson | SentryBootstrap/ISentryHost，Go Kernel |
| gofer | 固定所属sentry | attachMounts交付原LISAFS源 |
| executor | 所属sentry、nativeThreads | 原ExecutorBootstrap与共享/control FD |
| 后续gpu | 由自己的Arguments定义 | 专属AIDL/资源，存储按业务需要 |

每个角色同名.kt文件，Arguments/Factory/Binder与专用实现留在该类内部。Factory不加载native、不保存Context；create给新Role传入WorkerEnvironment。Role直接取得Context和协程作用域，数据库能力不受框架假定。

native库按选定角色初始化，Supervisor和Factory枚举不装Go/Rust。新增角色及AutoService标注的Factory即进入共同管理，不改中央when、Service KSP或组件组。[完整自动接入边界](worker-role-framework.md)

一个sentry持有唯一可空gofer引用与多个executor；stub空闲上限1，同sentry复用，热路径不扫描Factory、不调Binder/Room。
