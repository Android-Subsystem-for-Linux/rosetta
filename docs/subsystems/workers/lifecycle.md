# Worker 启动、认养与回收

[文档目录](../../README.md) · [管理链](management.md) · [空闲 executor](executor-pool.md) · [术语表](../../guide/glossary.md)

**Supervisor 持有每个 Worker 的启动记录，并以 `BIND_IMPORTANT` 绑定每个 Worker；Sentry 另外持有 `executor`（及可选 `display`）的绑定，用于共享页回收前的死亡确认；`engine`、`audio`、`sentry` 与 `display` 持有自身保活（`retainSelf = true`），Supervisor 重启期间继续运行。一个 Worker 只有在原 `IWorker` Binder 确认死亡后才释放组件；Supervisor 重启时沿进程树认养仍存活的原实例，不创建替代进程。** 角色没有自己的 FGS，这些连接不能因 Supervisor 更替而丢失。

```mermaid
flowchart TB
    Sup["Supervisor：WorkerTree"] --> Eng["engine（常驻）"]
    Sup --> RS["sentry（runsc 容器，命名）"]
    Eng --> S["sentry（docker 容器）"]
    S --> E["executor"]
    RS --> E2["executor"]
    S --> Pool["原 stub available 列表 / 空闲复用"]
    Pool --> E
    E --> Stop["关闭角色 / 原实例自终止"]
    Stop --> Keep["清理期间<br/>保持重要绑定"]
    Keep --> Death["原 IWorker Binder 死亡"]
    Death --> Unbind["立即解绑"]
    Unbind --> Free["释放组件、停止后代"]
```

## 启动

- Supervisor 在创建时立即确认前台状态，每次 `onStartCommand` 也同步调用同一前台确认逻辑，再返回 `START_STICKY`。已有绑定实例收到新的前台启动请求时不一定再次执行 `onCreate`，所以不能只在创建时调用 `startForeground`，见 [Android 前台服务启动约定](https://developer.android.com/develop/background-work/services/fgs/launch)。初始化由原就绪门协调，不新增启动状态接口。
- WorkerService 在 `onCreate` 中、角色加载 Go 之前用 `PR_SET_DUMPABLE` 把进程设为可转储。zygote 把既不 debuggable 也不 profileable 的 App 进程设为不可转储，`/proc/self/auxv` 随之无法打开；以库方式加载的 Go 运行时只能从这里取得 vDSO 与 CPU 特性，gVisor 也从这里读取交给 guest 的 HWCAP。读不到时 guest 的 AT_HWCAP 为 0，`/proc/cpuinfo` 没有特性：glibc、V8 等用 LDXR/STXR 循环代替 LSE 原子指令，这些[独占区域](../execution/codegen.md#独占访问)不进跳转表，每次进出都回 Rust，加密与校验也不用 AES、CRC 指令。可转储是 profileable App 的进程状态，安全影响见[安全模型](../../architecture/security.md)。
- 新建使用 [BIND_AUTO_CREATE](https://developer.android.com/reference/android/content/Context#BIND_AUTO_CREATE) 与 BIND_IMPORTANT（Android API 29+ 通过后台 `Executor` 重载异步回调，不阻塞主线程）；Sentry 对 executor 的保活连接同样使用 BIND_IMPORTANT，建立后必须匹配同一 IWorker/角色 Binder。
- 连接建立后 Supervisor 调用 `IWorker.attachHost`，交付绑定到该 Worker 的 `IWorkerHost`，然后才把记录提交为 READY 并把 endpoint 交给调用方。角色的首次业务初始化（`ISentry.initialize`、engine 启动 dockerd）在拿到 host 之后进行。
- `engine`、`audio`、`sentry` 与 `display` 在 Role 上声明 `retainSelf = true`，由 `WorkerService` 在 `bound` 前建立自身保活绑定；关停时先关闭 `Role`，最后才释放自身保活，否则没有其他客户端时 AMS 会在关停途中销毁 Service。协程与 Service 销毁顺序见[协程树](management.md#service-的协程树)。

## 认养存活实例

```mermaid
sequenceDiagram
    participant T as 新 Supervisor
    participant P as 存活的顶层 Worker
    participant C as 它的子进程
    T->>P: IWorker.connect，匹配固定描述与出生令牌
    T->>P: attachHost(新 IWorkerHost)
    T->>P: children()
    P-->>T: 原 WorkerRef[]
    T->>C: 逐个 connect + attachHost，再递归 children()
    T->>T: 退役未被认养的记录，保留命名的死亡记录
    T->>T: 启动未认养到的常驻角色，打开就绪门
```

| 规则 | 内容 |
|---|---|
| 只接回原实例 | 先用不含 AUTO_CREATE 的绑定观察已有实例，核对原 Binder 及出生描述后，再在原 ServiceConnection 上补充 AUTO_CREATE 保活。旧管理端解绑时新管理端已有保活，观察阶段不创建替代进程 |
| 沿树认养 | 只从 READY 的顶层记录开始；子进程必须出现在父进程 `children()` 的返回里，且记录的父进程与状态一致。Sentry 不列出正在退役的 executor |
| 新 host 与首次初始化分开 | 认养时再次调用 `attachHost` 交付新的 `IWorkerHost`；角色据此替换旧 host（Sentry 交给 Go 侧的 executor 创建通道，engine 换给 task 运行时），不重复 `initialize` 或启动 dockerd |
| 其余记录 | STARTING 的不完整引导、父进程已不在或未被列出的记录都停止并退役；命名的 DEAD 记录保留 |
| 没有原 Binder | 只有公开 AMS 信息同时确认原 Service 与对应组件进程都不存在时才退役；查询不确定或进程仍在时保留原占用。连接失效结果先于死亡回调发布，回收依赖实例时可以读取它，避免互相等待 |
| 身份 | instanceToken 区别进程出生，不替代原 Binder 与父进程匹配，也不是恶意 executor 的授权凭证 |

Supervisor 死亡期间，存活的 Sentry 观察到旧 host 的 Binder 死亡，等待认养；它不能创建新的 executor，已有地址空间继续运行。这段时间里结束的 runsc 容器无法报告退出码，恢复时它的记录随认养失败一起删除。

## 停止与级联

```mermaid
flowchart TB
    Stop["stopWorker / IWorkerHost.stop / 父进程死亡"] --> Children["先停止全部后代"]
    Children --> Self["请求原实例自终止<br/>保留重要绑定"]
    Self --> Death["原 IWorker Binder 死亡"]
    Death --> Retire["解绑、释放组件"]
    Retire --> Record{"请求停止？"}
    Record -->|是| Delete["删除记录"]
    Record -->|"否，且为命名的非常驻顶层 Worker"| Dead["保留 DEAD 记录与退出码"]
    Record -->|"否，常驻角色"| Restart["按退避重启"]
```

1. 停止先停止后代，再由管理端持原 IWorker 引用发起自终止，并保留重要绑定。`IWorker.stop` 是异步请求，原 Binder 确认死亡前释放全部重要绑定，可能让 Android 冻结仍在清理的 Worker。
2. executor 的 Sentry 绑定保持到原 Binder 死亡，用于[最终退役](executor-pool.md#最终退役)的共享页回收确认。Sentry 关闭子绑定集合时，先封闭新绑定并请求全部原 executor 自终止，等各自原 Binder 死亡后才结束观察作用域；集合项由死亡回调移除。
3. 死亡处理先立即解绑，再执行记录退役与组件释放，避免 AUTO_CREATE 重建进程；自身保活在角色关闭时释放。关闭和解绑幂等，先到的死亡与迟到的连接统一归入原操作。

stopSelf、解绑、空闲或超时都不算死亡。尚未取得 Binder 的绑定失败也要取消创建并处理晚到连接；未确认终结时保留组件占用。不根据 executor 自报的 PID 杀其他进程，语义见 [ServiceConnection](https://developer.android.com/reference/android/content/ServiceConnection)。

`IWorkerHost.stop` 只接受调用者自己的子进程。旧回调与 endpoint 固定属于原 WorkerId，不能操作同名的新 Worker。

## engine 重启

engine 意外死亡时，它的全部 Sentry 随之停止。Supervisor 按退避重启 engine，dockerd 启动后看到 task 都不在，按上游流程把容器记为退出并执行重启策略，与没有 live-restore 的 dockerd 重启相同。容器的宿主文件与 dockerd 的数据目录不受影响。

## 错误与停止请求

- 普通业务错误经 Binder 返回调用方，不终止整个 Worker；调用超时或取消才请求停止，避免遗留未完成的资源操作。`goasync` 产出的 `GoException` 与 gomobile checked exception 经 `ParcelResult` / `Role.syncBinder` 在 Binder 边界转为可序列化的 `IllegalStateException`。
- 停止请求携带原 WorkerId，WorkerService 只终止出生 ID 匹配的实例；迟到的 ServiceConnection 即使交付同组件的新 Binder，也不能停止另一个 Worker。
- 不同出生参数的重复绑定返回空绑定，不让原实例崩溃。

## 设备重启

Supervisor 用公开 SDK 的 [BOOT_COUNT](https://developer.android.com/reference/android/provider/Settings.Global#BOOT_COUNT) 区分设备重启与同次启动内的服务重连。

```mermaid
flowchart TB
    Start["Supervisor 启动"] --> Boot["读取 BOOT_COUNT"]
    Boot --> Same{"与 DB 相同？"}
    Same -->|是| Adopt["沿树认养原 Worker"]
    Same -->|否| Tx["同一 Room 事务<br/>清空 workers 表"]
    Tx --> Keep["保留宿主文件元数据"]
    Keep --> Ready["登记当前 BOOT_COUNT，启动常驻角色"]
```

设备重启使旧进程全部终结，不需要再等旧 Binder；runsc 容器的死亡记录也随之清除。空库首次登记当前次数；读取失败明确报错，不把超时当作重启。

## 停止后的容器

容器的 init 退出时，Sentry 经 `IWorkerHost.exited` 报告退出码、通知 `ISentryListener`，等 executor 停止后结束自己的进程。runsc 容器因此只剩命名的死亡记录：`runsc state`、`list` 与 `wait` 从记录回答 stopped、bundle 与退出码，start、exec、pause、resume 和 checkpoint 报错，`runsc delete` 删除记录。Sentry 进程在报告退出码之前死亡时，记录的退出码为 137。restore 代替 start，把 created 容器转为 running；checkpoint 不改变状态，未带 `--leave-running` 时容器随 init 以 0 退出进入 stopped。删除不清除共享宿主文件的所有权、xattr 或 l2s 对象。

memfd 在最后的 FD 或映射释放后回收；只关闭界面或重启 Supervisor 不保证回收存活 Worker 持有的内存。
