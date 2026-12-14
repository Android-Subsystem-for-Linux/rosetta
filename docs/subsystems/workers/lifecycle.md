# Worker 生命周期与空闲 executor 复用

[文档目录](../../README.md) · [进程树与角色架构](architecture.md) · [systrap 接缝](../kernel/systrap.md) · [术语表](../../guide/glossary.md)

**Supervisor 以 `BIND_IMPORTANT` 绑定每个 Worker 并持有其出生记录；`engine`、`audio`、`sentry` 与 `display` 声明 `retainSelf = true` 自行保活以跨越 Supervisor 重启；Sentry 另持有 `executor`（及可选 `display`）的重要绑定用于共享页回收前的死亡确认。任何 Worker 都只在原 `WorkerControl` Binder 确认死亡后才释放组件槽位；Supervisor 重启时沿进程树认养存活原实例，不创建替代进程。**

```mermaid
flowchart TB
    Sup["Supervisor：WorkerTree"] --> Eng["engine（常驻）"]
    Sup --> RS["sentry（runsc 容器，命名）"]
    Eng --> S["sentry（docker 容器）"]
    S --> Pool["stub available 列表 / 空闲复用"]
    Pool --> E["executor"]
    RS --> E2["executor"]
    E --> Stop["关闭角色 / 原实例自终止"]
    Stop --> Keep["清理期间保持重要绑定"]
    Keep --> Death["原 WorkerControl Binder 死亡"]
    Death --> Unbind["立即解绑"]
    Unbind --> Free["释放组件、停止后代"]
```

---

## 启动

- **前台服务确认**：Supervisor 在 `onCreate` 与每次 `onStartCommand` 中都同步调用同一前台确认逻辑再返回 `START_STICKY`（已有绑定实例收到新的前台启动请求时不一定重跑 `onCreate`，见 [Android FGS 启动约定](https://developer.android.com/develop/background-work/services/fgs/launch)）。初始化由原就绪门协调，不新增状态接口。
- **可转储状态（`PR_SET_DUMPABLE`）**：`WorkerService` 在 `onCreate` 中、角色加载 Go 之前将进程设为可转储。zygote 对既非 debuggable 也非 profileable 的进程默认关闭 dumpable，导致 `/proc/self/auxv` 不可读，Go 运行时与 gVisor 均无法取得 vDSO 与 `AT_HWCAP`（缺失时 glibc/V8 退化为 `LDXR`/`STXR` 独占循环，无法进跳转表且失去 AES/CRC 指令）。安全影响见[安全模型](../../architecture/security.md)。
- **重要绑定与交付顺序**：新建使用 `BIND_AUTO_CREATE | BIND_IMPORTANT`（API 29+ 经后台 `Executor` 回调，不阻塞主线程）；Sentry 对 `executor` 的保活连接同样使用 `BIND_IMPORTANT` 并核对原 `WorkerControl`/角色 Binder。连接建立后 Supervisor 先调用 `WorkerControl.attachHost` 交付专属 `WorkerHost`，再把记录提交为 `READY` 并返回 endpoint；角色的首次业务初始化（`SentryControl.initialize`、engine 启动 `dockerd`）均在拿到 host 之后进行。
- **自身保活（`retainSelf`）**：`engine`、`audio`、`sentry`、`display` 由 `WorkerService` 在 `bound()` 前建立自身保活绑定；关停时先完成 `Role.close()`，最后才释放自身保活，防止无其他客户端时 AMS 在关停途中销毁 Service。

---

## 认养存活实例

```mermaid
sequenceDiagram
    participant T as 新 Supervisor
    participant P as 存活的顶层 Worker
    participant C as 它的子进程
    T->>P: 无 AUTO_CREATE 观察绑定 + WorkerControl.connect 核对描述与令牌
    T->>P: 补充 AUTO_CREATE 保活 + attachHost(新 WorkerHost)
    T->>P: children()
    P-->>T: 原 WorkerRef[]
    T->>C: 逐个 connect + attachHost，再递归 children()
    T->>T: 退役未认养记录，保留命名 DEAD 记录
    T->>T: 启动未认养的常驻角色，打开就绪门
```

| 规则 | 契约 |
|---|---|
| 只接回原实例 | 先以不含 `AUTO_CREATE` 的绑定观察已有实例，核对原 Binder 与出生描述后，再在同一 `ServiceConnection` 上补充 `AUTO_CREATE` 保活；观察阶段不创建替代进程 |
| 沿树认养 | 只从 `READY` 顶层记录出发；子进程必须出现在父进程 `children()` 返回中且父进程与状态匹配。Sentry 不列出正在退役的 executor |
| 新 host 与初始化分离 | 认养时再次调用 `attachHost` 替换旧 host（Sentry 切给 Go 的 executor 通道，engine 换给 task 运行时），不重复 `initialize` 或启动 `dockerd` |
| 其余记录 | `STARTING` 残缺引导、父进程已死或未被列出的记录一律停止并退役；命名顶层 `DEAD` 记录保留 |
| 无原 Binder 时的退役条件 | 仅当公开 AMS 信息同时确认原 Service 与对应进程均不存在时才退役；查询不确定或进程仍在时保留占用。连接失效先于死亡回调发布，避免回收链互等 |

Supervisor 死亡期间，存活的 Sentry 感知旧 host Binder 死亡并等待认养：此时无法创建新 executor，已有地址空间继续运行；期间结束的 runsc 容器无法上报退出码，恢复时随认养失败一并清理。

---

## 停止与级联

```mermaid
flowchart TB
    Stop["stopWorker / WorkerHost.stop / 父进程死亡"] --> Children["先递归停止全部后代"]
    Children --> Self["持原 WorkerControl 发起自终止<br/>保持重要绑定"]
    Self --> Death["原 WorkerControl Binder 死亡"]
    Death --> Retire["立即解绑、释放组件"]
    Retire --> Record{"请求停止？"}
    Record -->|是| Delete["删除记录"]
    Record -->|"否，命名非常驻顶层 Worker"| Dead["保留 DEAD 记录与退出码"]
    Record -->|"否，常驻角色"| Restart["按退避重启"]
```

1. **先停后代、保活至死亡**：`WorkerControl.stop(expectedId)` 是异步请求，原 Binder 确认死亡前不得释放重要绑定，否则 Android 可能冻结仍在清理的 Worker。
2. **Sentry 子绑定回收**：Sentry 关闭子绑定集合时先封闭新绑定并请求全部原 executor 自终止，等各自原 Binder 死亡后才结束观察作用域；死亡回调负责移除与解绑。
3. **先解绑再退役**：死亡回调先立即 `unbindService` 再执行记录退役与槽位释放，防止 `AUTO_CREATE` 拉起新进程。关闭与解绑均幂等；`stopSelf`、解绑、空闲或超时都不算死亡，未确认终结时保留组件占用。
4. **身份隔离**：`WorkerControl.stop` 校验 `expectedId` 仅终止出生 ID 匹配的实例；`WorkerHost.stop` 仅允许停止调用者自己的子进程；绝不依据 executor 自报 PID 查杀其他进程。

### 错误、engine 重启与设备重启

- **错误边界**：普通业务错误经 Binder 返回，不终止 Worker；调用超时或取消才请求停止。`goasync` 的 `GoException` 与 gomobile checked exception 经 `BinderRpc` 转为可序列化的 `IllegalStateException`。不同出生参数的重复绑定返回空绑定，不令原实例崩溃。
- **engine 重启**：`engine` 意外死亡时其全部 Sentry 级联停止；Supervisor 按退避重启 `engine`，`dockerd` 启动后按无 live-restore 语义将容器记为退出并执行重启策略，宿主文件与数据目录不受影响。
- **设备重启**：Supervisor 通过公开 SDK [`Settings.Global.BOOT_COUNT`](https://developer.android.com/reference/android/provider/Settings.Global#BOOT_COUNT) 区分设备重启与同次启动内重连。值变化时在同一 Room 事务中清空 `workers` 表（保留宿主文件元数据），登记新 `BOOT_COUNT` 并启动常驻角色；读取失败直接报错。
- **停止后的 runsc 容器**：容器 init 退出时 Sentry 经 `WorkerHost.exited` 上报退出码、通知 `SentryListener`，待 executor 停止后自终止；runsc 容器保留命名 `DEAD` 记录供 `state`/`list`/`wait` 查询（未上报前死亡记 `137`），`runsc delete` 删除记录（不清除共享宿主文件属性）。memfd 在最后 FD/映射释放后由内核回收。

---

## 空闲 executor 复用池

**stub 是 systrap 的原 subprocess 承载空间，在 Android 中由一个 `executor` Worker 承载，并非新角色。** 上游 `Release` 撤销非 stub 映射，最后一个 Context 引用释放后将存活 subprocess 放入 `available` 列表供 `newSubprocess` 复用；Android 接入在此基础上增加自适应容量控制与两级空闲淘汰，不预启动实例（参照上游 [subprocess.go](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/platform/systrap/subprocess.go) 与 [subprocess_pool.go](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/platform/systrap/subprocess_pool.go)）。

```mermaid
stateDiagram-v2
    [*] --> Active: 按需出生
    Active --> Cleaning: 原 Release
    Cleaning --> Idle: 全部 Context 释放且清理成功
    Idle --> Active: 同 Sentry 再次借出
    Cleaning --> Retiring: 清理失败 / 死亡 / 关闭
    Idle --> Retiring: 超目标 / 空闲超时 / 组件压力 / 容器停止
    Active --> Retiring: 死亡 / 停止
    Retiring --> Dead: 原 WorkerControl Binder 死亡与资源释放
    Dead --> [*]
```

### 池策略与清理边界

| 维度 | 契约与参数（`runtime/core/sentry/pkg/sentry/platform/systrap/stubhost_arm64.go`） |
|---|---|
| 所有权 | 每个 Sentry 独立池；空闲 `executor` 仍活着、仍占 512 槽位之一与重要绑定，不跨容器、不改角色复用 |
| 自适应目标 | 保留目标为 `clamp(ceil(peak / 2), 1, 4)`（单父进程串行 `fork+exec` 时 `peak=3` 保留 2 个，避免每次退池重建）；归还时若已达目标则立即退役 |
| 两级超时淘汰 | 池非空时挂 `45 s` 单次定时器（任意借出即取消，无常驻扫描）：到期退役空闲满 `45 s` 的实例，最近归还的最热实例保留至 `90 s`；池清空后 `peak` 归零 |
| 保留与清理 | 保留 `WorkerId`、窗口、线程与已装 seccomp、共享区、NDK Binder 代理与已交付映射文件的闲置引用（见[映射文件协议](../ipc/executor-channel.md#映射文件协议与闲置缓存)）；清理 guest 映射、翻译入口、寄存器/TLS/信号。整窗 `unmap`（`addr=0, len>=capacity`）同步清空 L1 代码区（打洞释放物理页）、清冷恢复 LRU 并调用 `mi_collect(true)` 归还堆页，热代码按需从共享 L2 持久缓存回填 |
| 热路径零管理开销 | `Active`/`Cleaning`/`Idle`/`Retiring` 仅维护在 Sentry 内存，借出/归还不调 Supervisor、不写 Room、不重新 `attach`；`SentryControl.executorUsage()` 按需返回快照 |
| 压力与关闭 | 槽位耗尽时 Supervisor 调 `WorkerControl.trim()`，Sentry 在池锁内取出全部 `Idle` 实例并于锁外走正常退役；容器关闭先封池再退役全部实例，最后销毁平台 MemoryFile |
| 进程显示名 | 清理期保留最后 guest 名，进入 `available` 时异步发布 `swapper`，再承载 guest 后按注册顺序选代表 ThreadGroup 发布新名（`vfork`/`CLONE_VM` 子进程不抢占存活代表） |

### 最终退役

空闲借出/归还沿上游引用计数与 `available` 列表；关闭、组件压力、超目标/超时或清理失败才进入最终退役：

1. **终止对端**：最后一个 Context 引用释放后，Go 关闭[终止 pipe](../ipc/executor-channel.md#执行端信号-pipe) 的最后写端触发内核向绑定进程发 `SIGKILL`，关闭持有的执行端 procfs 只读 FD，同时取消在途观察并释放持有的 NDK `AIBinder*`（`IExecutor`）。
2. **确认原 Binder 死亡**：`SpawnedExecutor.DetachAsync` 复用 Sentry 持有的 `ServiceBinding` 等待原 `WorkerControl` Binder 死亡（若 `attach` 完成前失败、终止 pipe 尚未武装，则走 `AbortAsync` 先调 `WorkerHost.stop` 再等死亡）。控制连接断开、发 `SIGKILL`、关闭 FD、解绑或超时均不能代替 Binder 死亡确认；确认失败时 Sentry 自行终止，禁止复用共享分配。
3. **释放共享页**：Binder 死亡确认后，Go 等待控制观察者与文件回收协程退出，再释放映射文件引用、共享栈、context queue、ThreadContext 区与 syscall 消息的 MemoryFile 分配。`executor` 整进程退出不等待执行线程 join，持久缓存仅发布完整事务。
4. **不确定引导保护**：若 `Spawn` 结果不确定、未取得可确认死亡的原 Binder，Sentry 将已可能交付的 8 KiB syscall 引导分配保留至自身进程终结，且不提前销毁仍有未确认持有者的私有 MemoryFile。

验收项见[测试](../../testing/overview.md#worker-与空闲-stub)。
