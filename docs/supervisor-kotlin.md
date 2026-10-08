# Supervisor 的两条管理链

[总览](target-architecture.md) · [数据模型](process-records.md) · [生命周期](process-lifecycle.md)

**Supervisor 是唯一产品 FGS；Kotlin/Room 实现，控制两类进程。**

```mermaid
flowchart TB
    Entry["UI / runsc"] --> Service["SupervisorService<br/>公开入口 / 就绪门"]
    Service --> C["SupervisorCoordinator<br/>容器与跨家族编排"]
    C --> SM["SystemManager<br/>SystemDao / SystemId"]
    C --> BM["SandboxManager<br/>SandboxDao / SandboxId"]
    SM --> S["SystemService<br/>sentry / gofer / 未来 gpu"]
    BM --> B["SandboxService<br/>executor / probe"]
    C --> P["HostPlatform<br/>单次探测 / 内存结果"]
    P --> BM
    SM --> DB[("同一个 rosetta.db")]
    BM --> DB
```

| 对象 | 职责 |
|---|---|
| SupervisorService | FGS、公开 AIDL、启动/恢复完成后的就绪门 |
| SupervisorCoordinator | 容器状态、退出回放、容量、删除；协调两类管理器，提供本容器 ISentryHost |
| SystemManager | 仅 System 的组件分配、类型化启动/连接/认养/停止、生死记录；每个 sentry 一组连接，组内至多一个 gofer |
| SandboxManager | 仅 Sandbox 的组件分配、executor/probe 创建与停止、生死记录；executor 为集合；probe 仅一个临时引用 |
| HostPlatform | 合并首次探测、验证写回、缓存结果；只向 SandboxManager 请求 probe |
| RosettaDatabase | 容器与两类管理 DAO；Go 表共享 schema |
| RunscBridge | TCP/stdio 桥接，消费容器 API |

两个管理器各自封闭，不继承万能进程管理器，不保存所有角色混合的 endpoint map。可复用少量 ServiceConnection/死亡等待工具，工具不解释角色、归属或数据库。角色实现逻辑仍位于自己的类中。

```mermaid
flowchart LR
    Tx["专用 DAO：占组件 + 出生记录"] --> Bind["事务外：AMS 绑定 / 角色资源初始化"]
    Bind --> Ready["条件提交 READY"]
    Bind -->|"失败"| Stop["停止原实例 / 解绑 / 确认死亡"]
    Stop --> Free["DEAD / 释放本家族组件"]
```

Binder、等待和文件 I/O 不在事务或主线程。恢复和正常新建是不同方法：恢复不调用 initialize/attach，也不把 AMS 重建当原实例。公开请求只能在恢复完成后进入；失败返回明确结果。

Supervisor 不加载 Go/a64shim/JNA 探测实现。Kotlin 只管理实际进程出生/死亡，stub 每次借出/归还留在 sentry 热路径；管理查询可从可信 sentry 获取活跃/清理/空闲快照，不逐次写 Room 或回调 Supervisor。

```mermaid
flowchart LR
    Binder["同步 Binder 入口<br/>先捕获 UID / PID"] --> Bridge["runBlocking · 仅入口"]
    Bridge --> Suspend["挂起管理函数 / Mutex"]
    Local["本地协程 / runsc"] --> Suspend
    Suspend --> DAO["挂起 DAO"]
    DAO --> Tx["Room 写连接 / 挂起事务"]
```

管理器、连接等待、容量等待、删除与 DAO 均为挂起调用。`runBlocking` 仅位于同步 Binder/gomobile 边界；回调和生命周期事件进入所有者的协程作用域。事务使用配置的 AndroidSQLiteDriver 对应的 `useWriterConnection` / `Transactor.withTransaction`，不使用 `runInTransaction`。组件选择与出生行在同一写事务中，事务内不获取管理器 Mutex、不调 Binder。关闭先完成临时操作和协程清理，再关闭数据库。
