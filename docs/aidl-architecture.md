# Worker 管理与角色 AIDL

[参数与返回类型](aidl-types.md) · [角色](process-roles.md) · [边界](process-boundaries.md) · [生命周期](process-lifecycle.md)

```mermaid
flowchart TB
    UI["UI / runsc"] --> Sup["ISupervisor / IContainer / IExecSession"]
    Sup --> WM["WorkerManager"]
    WM --> W["IWorker<br/>共同连接 / 自终止"]
    W --> C["WorkerConnection<br/>描述 + 标准业务Binder"]
    C --> S["ISentry"]
    C --> G["IGofer"]
    C --> E["IExecutor"]
    S --> H["ISentryHost<br/>仅本 sentry 的子实例申请"]
```

| 接口 | 调用方向 | 方法与职责 |
|---|---|---|
| ISupervisor | UI/runsc → Supervisor | create/get/list 容器；listWorkers → WorkerInfo[]；stopWorker(WorkerId) |
| IContainer / IExecSession | 客户端 → Supervisor / sentry | start/exec、信号、暂停/恢复、状态、退出订阅和删除 |
| IWorker | 管理端 → WorkerService | connect() → WorkerConnection；oneway stop(expectedId：WorkerId) → void，匹配出生ID后关闭本实例，不等待会因进程退出丢失的回复 |
| ISentry | Supervisor → sentry 角色 | initialize(SentryBootstrap, ISentryHost) → SentryState，一次；reconnectHost(ISentryHost) → SentryState；children() → SentryChildren；trimIdleExecutors()；原运行/exec/状态控制；releaseGofer(WorkerId)/releaseExecutor(WorkerId) |
| IGofer | sentry / 管理端 → gofer 角色 | attachMounts(MountSpec[]) → MountResult[]，一次 |
| IExecutor | sentry / 管理端 → executor 角色 | attach(ExecutorBootstrap, memoryFD, controlFD) → ExecutorReady，一次；createThread(sysmsgId) → tid；startThread(sysmsgId) |
| ISentryHost | sentry → Supervisor | spawnGofer() → GoferBinding；spawnAddressSpace(ExecutorBootstrap, memoryFD, controlFD) → ExecutorBinding；containerExited(exitCode) |
| GPU | 具体功能定义 | 专用角色接口，复用 IWorker 的共同生命周期 |

IWorker 只承载进程层的两个共同动作，不接受任意 role 字符串、JSON 命令或通用 execute。角色业务不堆入 IWorker；AIDL 不要求角色接口继承 IWorker。WorkerConnection用共同传输结构携带业务Binder，再由该Factory.asInterface适配专属接口；没有中央endpoint联合分支。Binder底层序列化细节不成为业务命令入口。

```mermaid
sequenceDiagram
    participant S as Supervisor
    participant M as WorkerManager
    participant A as AMS
    participant W as WorkerService
    S->>M: 固定 WorkerLaunch + 角色初始化动作
    M->>M: 事务占组件、登记 worker 与角色
    M->>A: 绑定普通 Worker 组件
    A->>W: 首次 onBind(WorkerLaunch)
    W->>W: 冻结身份，只构造选定角色的 Kotlin 壳
    W-->>M: IWorker
    M->>W: connect()
    W-->>M: 固定描述与角色业务Binder
    M->>M: 核对出生，再在事务外引导该角色
    M->>M: 条件提交 READY
```

stop 放在共同 IWorker，不为每个角色复制进程退出协议；角色内部 close 为挂起函数，回收原生 runtime/连接后终结自身。ISentry.stop 仍表示停止容器 Kernel 的业务动作，随后按 Worker 生命周期退役；它不是另一套组件回收接口。

ISentry.releaseGofer/releaseExecutor 是同步 void 管理方法，返回前完成对应重要绑定的释放；不沿用 oneway 的释放语义，避免 IWorker.stop 与 AUTO_CREATE 解绑竞争。内层仍用挂起函数，外层 Binder 桥接；调用期间不持有管理器锁或 Room 事务。进程最终死亡只由 Binder 生命周期确认。

executor 只获得执行引导 FD、原 systrap 和 native D-Bus，不接收 ISupervisor、ISentryHost 或注册 Binder。WorkerService 向管理端提供自身 IWorker，不等于向 executor 交付其他 Worker 的管理能力。

gofer 一次 attachMounts 交付原 LISAFS 文件源；无数据库引导或元数据 RPC。Sentry 直接访问 DB。AIDL 只负责低频管理/引导，缓存与执行热路径保持 native D-Bus / 原 systrap。没有内存后端选择接口或 probe AIDL。
