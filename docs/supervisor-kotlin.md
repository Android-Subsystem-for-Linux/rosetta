# Supervisor 的 Worker 管理链

[总览](target-architecture.md) · [记录](process-records.md) · [生命周期](process-lifecycle.md)

**Supervisor 是唯一产品 FGS，使用纯 Kotlin、协程和 Room 管理所有 Worker。**

```mermaid
flowchart TB
    Entry["UI / runsc"] --> Service["SupervisorService<br/>同步入口 / 就绪门"]
    Service --> C["SupervisorCoordinator<br/>容器与资源编排"]
    C --> WM["WorkerManager<br/>统一出生 / 绑定 / 认养 / 回收"]
    WM --> DB[("Room / rosetta.db")]
    WM --> WS["WorkerService"]
    C --> Session["每容器一个运行引用<br/>sentry + 唯一 gofer + executor 集合"]
    Session --> Host["本容器 ISentryHost"]
    Host --> WM
```

| 对象 | 职责 |
|---|---|
| SupervisorService | FGS、公开 AIDL 和启动恢复后的就绪门 |
| SupervisorCoordinator | 容器状态、容量、退出回放、删除与统一池压力处理 |
| WorkerManager | 共同生命周期和组件池；持有各 Worker 的原管理连接；角色初始化通过类型明确的调用者动作注入 |
| 每容器运行引用 | 一个 sentry；gofer 单个可空引用；executor 确有多个实例，使用集合 |
| RosettaDatabase / WorkerDao | Supervisor公共出生/参数快照与容器关系的原子预留、条件状态更新和FK删除 |
| RunscBridge | TCP/stdio 桥接，消费容器/Worker API |

WorkerManager/Service通过RoleFactoryRegistry查询已缓存Factory，创建一个带Context的Role。框架不强制数据库接口，业务Role可按需要自行使用DB，公共出生/快照由Supervisor的WorkerStore保存。新增角色不复制manager、ServiceConnection、死亡等待或公共存储算法。Supervisor 不加载 Go/a64shim，不执行内存探测。

```mermaid
flowchart LR
    Reserve["挂起短事务<br/>占组件 + 出生/角色行"] --> Bind["事务外 AMS 绑定"]
    Bind --> Init["事务外专属资源引导"]
    Init --> Commit["短事务条件提交 READY"]
    Bind --> Failure["失败 / 取消"]
    Init --> Failure
    Failure --> Stop["回收原实例 / 确认死亡"]
    Stop --> Free["事务释放占用"]
```

管理器 Mutex 只保护短时内存状态和进行中操作，不包住 Binder、I/O、死亡等待或初始化。并发启动通过统一组件 UNIQUE 与进行中任务协调；一个 WorkerId 的停止操作只执行一次。数据库事务不获取管理器 Mutex，不等待角色回调。

启动任务归 WorkerManager 的受控作用域所有；取消与失败进入同一回收流程。回收在有界 NonCancellable 段完成必须释放的资源；未确认死亡保留 STOPPING/组件占用，不能靠 finally 假装成功。先阻止新申请，再关闭进行中任务和绑定，最后关闭数据库。

```mermaid
flowchart LR
    Binder["同步 Binder/gomobile 入口<br/>先捕获 UID/PID"] --> Bridge["runBlocking · 仅最外层"]
    Bridge --> Suspend["挂起管理函数 / Mutex"]
    Local["本地协程 / runsc"] --> Suspend
    Suspend --> DAO["挂起 DAO"]
    DAO --> Tx["useWriterConnection<br/>Transactor.withTransaction"]
```

进入挂起领域后不再次 runBlocking；生命周期与死亡回调投递到所有者作用域。Room 使用 sqlite-framework 的 AndroidSQLiteDriver 和挂起写事务，不使用 runInTransaction。主线程只处理轻量 Service 生命周期，原生装载和资源引导在后台。

恢复方法只认养原实例，不调用新建的 initialize/attach。主动退役先撤销所有者保活/管理绑定，再终止原实例，防止 AUTO_CREATE 把旧身份重建；跨角色依赖的停止由 Coordinator 编排。stub 高频借出/归还留在 sentry，查询 usage 按需取快照；统一 Worker 管理不把热路径变成 Binder 或 SQL 操作。
