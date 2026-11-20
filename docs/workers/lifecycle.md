# Worker 启动、认养与回收

[文档目录](../README.md) · [管理链](management.md) · [空闲 executor](executor-pool.md) · [术语表](../guide/glossary.md)

**Supervisor 持有统一启动记录和管理绑定；存活的 sentry 持有自身保活，以及它所有 executor 的重要绑定。一个 Worker 只有在原 IWorker Binder 确认死亡后才释放组件，Supervisor 更替时认养仍存活的原实例，不创建替代进程。** 角色没有自己的 FGS，这些连接不能因 Supervisor 更替而丢失。

```mermaid
flowchart TB
    C["Supervisor"] --> M["WorkerManager<br/>统一组件池"]
    M --> S["sentry：容器 Kernel"]
    M --> E["executor：固定属于 sentry"]
    S --> Pool["原 stub available 列表 / 空闲复用"]
    Pool --> E
    S --> Stop["关闭角色 / 原实例自终止"]
    E --> Stop
    Stop --> Keep["清理期间<br/>保持重要绑定"]
    Keep --> Death["原 IWorker Binder 死亡"]
    Death --> Unbind["立即解绑"]
    Unbind --> Free["WorkerDao 释放组件"]
```

## 启动

- Supervisor 在创建时立即确认前台状态，每次 `onStartCommand` 也同步调用同一前台确认逻辑，再返回 `START_STICKY`。已有绑定实例收到新的前台启动请求时不一定再次执行 `onCreate`，所以不能只在创建时调用 `startForeground`，见 [Android 前台服务启动约定](https://developer.android.com/develop/background-work/services/fgs/launch)。初始化由原就绪门协调，不新增启动状态接口。
- 新建使用 [BIND_AUTO_CREATE](https://developer.android.com/reference/android/content/Context#BIND_AUTO_CREATE)；sentry 的子实例保活连接同时使用 BIND_IMPORTANT，建立后必须匹配同一 IWorker/角色 Binder。
- `retainSelf` 返回同一个同时实现 ServiceConnection 与 AutoCloseable 的绑定对象，关闭它即解绑自身保活。协程与 Service 销毁顺序见[协程树](management.md#service-的协程树)。

## 认养存活实例

```mermaid
sequenceDiagram
    participant C as 新 Supervisor
    participant M as WorkerManager
    participant S as 存活 sentry
    C->>M: 从 workers/角色记录接回原 sentry
    M->>S: IWorker.connect，匹配固定描述与出生令牌
    C->>S: reconnectHost，本容器 ISentryHost
    S-->>C: 原状态、ExecutorSnapshot[]
    C->>M: 按原 WorkerRef 接续全部 executor
    M->>M: 核对原 Binder、组件、ID、固定归属
    C->>M: 回收无存活所有者或未完成引导的实例
    C->>C: 恢复完成后打开就绪门
```

| 规则 | 内容 |
|---|---|
| 只接回原实例 | 先用不含 AUTO_CREATE 的绑定观察已有实例，核对原 Binder 及出生描述后，再在原 ServiceConnection 上补充 AUTO_CREATE 保活。旧管理端解绑时新管理端已有保活，观察阶段不创建替代进程，也不重复 initialize/attach |
| 状态 | STARTING 的不完整引导回收后新建；READY 只有原角色资源和所有者仍在时才可认养。sentry 的原池与控制 D-Bus 保留 |
| 没有原 Binder | 只有公开 AMS 信息同时确认原 Service 与对应组件进程都不存在时才退役；查询不确定或进程仍在时保留原占用。连接失效结果先于死亡回调发布，回收依赖实例时可以读取它，避免互相等待 |
| 身份 | instanceToken 区别进程出生，不替代原 Binder 与固定归属匹配，也不是恶意 executor 的授权凭证 |
| 失去 sentry | 它的全部 executor 都回收，包括 idle，不转交给新 sentry |

## 停止与删除

```mermaid
flowchart TB
    Delete["关闭新申请 / 删除容器"] --> Seal["封闭 sentry 原池"]
    Seal --> Stop["停止 guest / 关闭全部子角色<br/>最终关闭 sentry"]
    Stop --> Death["确认生产者死亡与引用终态"]
    Death --> Data["删除容器管理记录<br/>保留共享文件及属性"]
    Data --> Rows["按 FK 删除角色、worker、容器记录"]
    Rows --> Release["释放容器 ID"]
```

1. 停止先关闭新申请，管理端持原 IWorker 引用发起自终止，并保留重要绑定。`IWorker.stop` 是异步请求，原 Binder 确认死亡前释放全部重要绑定，可能让 Android 冻结仍在清理的 Worker。
2. executor 的 Sentry 绑定保持到原 Binder 死亡，用于[最终退役](executor-pool.md#最终退役)的共享页回收确认。Sentry 关闭子绑定集合时，先封闭新绑定并请求全部原 executor 自终止，等各自原 Binder 死亡后才结束观察作用域；集合项由死亡回调移除。
3. 死亡处理先立即解绑，再执行记录退役与组件释放，避免 AUTO_CREATE 重建进程；Sentry 自身保活在角色关闭时释放。关闭和解绑幂等，先到的死亡与迟到的连接统一归入原操作。

stopSelf、解绑、空闲或超时都不算死亡。尚未取得 Binder 的绑定失败也要取消创建并处理晚到连接；未确认终结时保留组件占用。不根据 executor 自报的 PID 杀其他进程，语义见 [ServiceConnection](https://developer.android.com/reference/android/content/ServiceConnection)。

`stopWorker(sentry)` 由 SupervisorCoordinator 编排整个容器停止；手动停止 executor 也走同一死亡与资源回收流程，Sentry 通过原绑定观察死亡。WorkerManager 的共同回收不复制角色归属，Sentry 死亡后的 executor 级联由 Coordinator 负责。并发停止和删除共用一个受控操作，退出订阅支持晚到回放；旧回调与 endpoint 固定属于原 WorkerId 和容器实例，不能操作同名的新容器。失败时保留 ID 与待回收记录，不删除其他容器共享的 rootfs 源。

## 错误与停止请求

- 普通业务错误经 Binder 返回调用方，不终止整个 Worker；调用超时或取消才请求停止，避免遗留未完成的资源操作。gomobile 的 checked exception 在角色 Binder 边界转为 IllegalStateException。
- 停止请求携带原 WorkerId，WorkerService 只终止出生 ID 匹配的实例；迟到的 ServiceConnection 即使交付同组件的新 Binder，也不能停止另一个 Worker。
- 不同出生参数的重复绑定返回空绑定，不让原实例崩溃。

## 设备重启

Supervisor 用公开 SDK 的 [BOOT_COUNT](https://developer.android.com/reference/android/provider/Settings.Global#BOOT_COUNT) 区分设备重启与同次启动内的服务重连。

```mermaid
flowchart TB
    Start["Supervisor 启动"] --> Boot["读取 BOOT_COUNT"]
    Boot --> Same{"与 DB 相同？"}
    Same -->|是| Adopt["认养原 Worker Binder"]
    Same -->|否| Tx["同一 Room 事务<br/>退役旧 worker/角色，活容器置 stopped"]
    Tx --> Keep["保留宿主文件元数据"]
    Keep --> Ready["登记当前 BOOT_COUNT，进入就绪"]
```

设备重启使旧进程全部终结，不需要再等旧 Binder。空库首次登记当前次数；读取失败明确报错，不把超时当作重启。

## 停止后的容器

stopped 容器可以枚举、查询终态、订阅退出和删除。没有活 sentry 的容器不接受 start、restore、exec、pause、resume 和 checkpoint，signal 不再调用 Binder。restore 代替 start，把 created 容器转为 running；checkpoint 不改变状态，未带 `--leave-running` 时容器随 init 以 0 退出进入 stopped。删除只清理容器管理记录，不清除共享宿主文件的所有权、xattr 或 l2s 对象。

memfd 在最后的 FD 或映射释放后回收；只关闭界面或重启 Supervisor 不保证回收存活 Worker 持有的内存。
