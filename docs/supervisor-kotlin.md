# Supervisor

[总览](target-architecture.md) · [身份](process-boundaries.md) · [数据库](supervisor-database.md)

**管理逻辑使用 Kotlin / Room；唯一产品 FGS，不加载 Go 或 a64shim。**

```mermaid
flowchart TB
    Entry["Service / UI Binder / runsc"] --> Coordinator["SupervisorCoordinator<br/>启动记录、状态机、容器控制"]
    Coordinator --> Bindings["WorkerBindings<br/>AMS、固定角色、实例引用、死亡"]
    Coordinator --> Platform["HostPlatform<br/>一个探测任务或完成结果"]
    Coordinator --> Room["RosettaDatabase<br/>Room + sqlite-framework"]
    Bindings --> S["可信 system 服务"]
    Bindings --> W["Sandbox · 仅执行"]
    Platform --> P["临时 MemoryProbe · JNA/libc"]
    Room --> DB[("rosetta.db")]
```

| 类 | 拥有的职责 |
|---|---|
| SupervisorService | 即时 FGS、Service 生命周期、公开入口和就绪门 |
| SupervisorCoordinator | 唯一启动记录、容器状态、退出订阅、容量、认养、删除；本容器 ISentryHost |
| WorkerBindings | Kotlin 组件选择、AMS 绑定、角色 endpoint、实际实例引用、退出与组件回收 |
| HostPlatform | 全局一次性内存后端选择、结果缓存、临时工具清理 |
| RosettaDatabase | 类内实体/DAO、短事务、状态和所有权条件更新 |
| RunscBridge | Kotlin TCP/stdio 桥接，只调用容器控制 |

所有权由管理端决定，不把目标进程的注册请求作为身份来源。Sandbox 的运行属性不参与管理授权或可信进程 kill 分支。初始化和认养分开：前者建立资源，后者接回已有引用。

```mermaid
flowchart LR
    Record["事务：创建启动记录"] --> Bind["事务外绑定与资源初始化"]
    Bind --> Ready["条件提交就绪状态"]
    Bind -->|"失败"| Cleanup["终止该实例、撤销绑定、清理记录"]
    Exit["真实退出"] --> Once["按固定所有者提交终态"]
    Once --> Notify["一次通知，晚订阅回放"]
```

Binder、等待和文件 I/O 不在 DB 事务中，数据库不在主线程操作。容量由首个实际执行实例确定，后续不能更小。停止删除先确认旧生产者死亡，再删缓存记录与目录，最后释放 ID。

组件、公有容器管理、可信 sentry 的 scoped Host、Sandbox 执行入口分别持有明确能力；不设通用注册、命令总线或无类型 role()。
