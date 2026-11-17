# Worker 启动、恢复与回收

[文档目录](../README.md) · [术语表](../guide/glossary.md)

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

Supervisor 持有统一启动记录和管理绑定。存活 sentry 持有自身保活，以及活跃/清理/空闲 executor 的真实重要绑定。角色没有自己的 FGS；这些连接不能因 Supervisor 更替而丢失。

Supervisor 在创建时立即确认前台状态，每次 `onStartCommand` 也同步调用同一前台确认逻辑，再返回 `START_STICKY`。已有绑定实例收到新的前台启动请求时不一定再次执行 `onCreate`，因此不能只在创建时调用 `startForeground`。初始化仍由原就绪门协调，不新增启动状态接口。见 [Android 前台服务启动约定](https://developer.android.com/develop/background-work/services/fgs/launch)。

retainSelf 返回同一个同时实现 ServiceConnection 与 AutoCloseable 的绑定对象；关闭该对象即解绑自身保活，不另包装一个关闭接口。协程与 Service 销毁顺序见[生命周期根](management.md#service-的协程树)。

新建使用 BIND_AUTO_CREATE；sentry 的子实例保活连接同时使用 BIND_IMPORTANT，建立后必须匹配同一 IWorker/角色 Binder。[绑定标志](https://developer.android.com/reference/android/content/Context#BIND_AUTO_CREATE)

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

认养只接回仍存活的原实例；绑定不使用 AUTO_CREATE，不重复 initialize/attach，不把 AMS 重建当原实例。STARTING 的不完整引导回收后新建；READY 只有原角色资源和所有者仍存在时才可认养。Sentry 的原池与控制 D-Bus 保留。

instanceToken 用来区别进程出生，不能替代原 Binder/固定归属匹配，也不作恶意 executor 的授权凭证。失去 sentry 时全部 executor 都回收，包括 idle；不把它们转交给新 sentry。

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

停止先关闭新申请，管理端持有原 IWorker 引用发起自终止并保留重要绑定。executor 的 Sentry 绑定保持到原 Binder 死亡，用于[最终退役的共享页回收确认](executor-pool.md#最终退役)。IWorker.stop 是异步请求；在原 Binder 确认死亡前释放全部重要绑定，可能让 Android 将仍在清理的 Worker 冻结。死亡处理先立即解绑，再执行记录退役与组件释放，避免 AUTO_CREATE 留存并重建进程；Sentry 自身保活在角色关闭时释放。关闭和解绑幂等，先到的死亡与迟到连接统一归入原操作。

Sentry 关闭子绑定集合时，先封闭新绑定并请求全部原 executor 自终止，等待各自原 Binder 死亡后才结束观察作用域；集合项由死亡回调移除，关闭过程不提前清空。Go 同时等待最终退役时仍能取得原死亡观察。

stopSelf、解绑、空闲或超时不能当作死亡；尚未取得 Binder 的绑定失败也需取消创建、处理晚到连接，未确认终结保留组件占用。不能根据 executor 自报 PID 杀其他进程。[ServiceConnection 语义](https://developer.android.com/reference/android/content/ServiceConnection)

恢复时不带 AUTO_CREATE。没有原 Binder 时，仅在公开 AMS 信息同时确认原 Service 与对应组件进程均不存在后退役；查询不确定或进程仍在时保留原占用。连接失效结果先于死亡回调发布，回收依赖实例时可读取该结果，避免相互等待。

普通业务错误经 Binder 返回调用方，不终止整个 Worker；调用超时或取消才请求停止，避免未完成的资源操作遗留。gomobile 的 checked exception 在角色 Binder 边界转为 IllegalStateException；业务接口仍保持原 AIDL 契约。

停止请求携带原 WorkerId；WorkerService 只终止匹配出生 ID 的实例。迟到 ServiceConnection 即使交付同组件的新 Binder，也不能停止另一个 Worker。不同出生参数的重复绑定返回空绑定，不使原实例崩溃。

认养先用不含 AUTO_CREATE 的绑定观察已有实例，核对原 Binder 及出生描述后，再在原 ServiceConnection 上补充 AUTO_CREATE 保活。旧管理端解绑时，新管理端已有保活；观察阶段不创建替代进程。

stopWorker(sentry) 由 SupervisorCoordinator 编排整个容器停止；手动停止 executor 也沿同一 Worker 死亡与资源回收流程处理，Sentry 通过原绑定观察死亡，不能把实例转交给另一个 Sentry。WorkerManager 的共同回收不自行复制角色归属，Coordinator 负责 Sentry 死亡后的 executor 级联。

并发停止/删除共用一个受控操作；退出订阅支持晚到回放。旧回调与 endpoint 固定属于原 WorkerId/容器实例，不能操作同名新容器。失败保留 ID 与待回收记录，不删除别的容器共享的 rootfs 源。

## 设备重启边界

Supervisor 使用公开 SDK 的 [BOOT_COUNT](https://developer.android.com/reference/android/provider/Settings.Global#BOOT_COUNT) 区分设备重启与同次启动内的服务重连。

```mermaid
flowchart TB
    Start["Supervisor 启动"] --> Boot["读取 BOOT_COUNT"]
    Boot --> Same{"与 DB 相同？"}
    Same -->|是| Adopt["认养原 Worker Binder"]
    Same -->|否| Tx["同一 Room 事务<br/>退役旧 worker/角色，活容器置 stopped"]
    Tx --> Keep["保留宿主文件元数据"]
    Keep --> Ready["登记当前 BOOT_COUNT，进入就绪"]
```

设备重启使旧进程全部终结，无须继续等旧 Binder。空库首次登记当前次数；读取失败明确报错，不把超时当重启。不迁移或清扫旧应用目录。

stopped 容器可枚举、查询终态、订阅退出和删除；没有活 sentry 的实例不接受 start/restore/exec/pause/resume/checkpoint，signal 无需再调 Binder。restore 代替 start，把 created 容器转为 running；checkpoint 不改变状态，未带 leave-running 时容器随 init 以 0 退出进入 stopped。删除只清理容器管理记录，不清除共享宿主文件的所有权、xattr 或 link2symlink 对象。

memfd 在最后 FD/映射释放后回收；仅关闭界面或重启 Supervisor 不保证回收存活 Worker 持有的内存。
