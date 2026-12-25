# Employee 生命周期与空闲 executor 复用

[文档目录](../../README.md) · [进程树与角色架构](architecture.md) · [asl 执行平台](../kernel/asl-platform.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/process/` · `framework/container/kotlin/` · `runtime/sentry/kotlin/` · `runtime/executor/kotlin/` · `runtime/sentry/go/pkg/sentry/platform/asl/`

**Supervisor 以 `BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定每个 Employee，并持久化其出生记录；除 `executor` 外，其余 9 类角色（`engine`、`audio`、`bluetooth`、`codec`、`camera`、`inference`、`sentry`、`graphics`、`tpm`）均声明 `retainSelf = true` 以跨越 Supervisor 重启。** 任何 Employee 仅在对应 `EmployeeControl` Binder 确认死亡后才释放组件槽位；Supervisor 重启时沿进程树认养存活实例并自动重放活跃 FGS 租约，不创建替代进程。

```mermaid
flowchart TB
    Sup["Supervisor：EmployeeTree"] -->|"Persistent 常驻"| Perm["engine"]
    Sup -->|"SharedSingleton 按需单例"| Single["audio · bluetooth · codec · camera · inference"]
    Sup --> RS["sentry（runsc 容器，命名）"]
    Perm --> S["sentry（docker 容器）"]
    S --> Pool["stub available 列表 / 空闲复用"]
    S -.-> Sub["可选具名子进程：graphics · tpm"]
    Pool --> E["executor"]
    RS --> E2["executor"]
    E --> Stop["关闭角色 / 实例自终止"]
    Stop --> Keep["清理期间保持重要绑定"]
    Keep --> Death["对应 EmployeeControl Binder 死亡"]
    Death --> Unbind["立即解绑"]
    Unbind --> Free["释放组件、停止后代"]
```

---

## 启动

- **前台服务确认与动态租约**：Supervisor 在每次 `onStartCommand` 中同步调用 `SupervisorFgsController.ensureForeground()` 再返回 `START_STICKY`，保证新前台启动请求不会把活跃动态 FGS 类型（如 `microphone` / `camera` / `connectedDevice`）覆盖回纯 `specialUse`。初始化由就绪门统一协调。
- **可转储状态（`PR_SET_DUMPABLE`）**：
  - `EmployeeService` 在 `onCreate` 中、角色懒加载 Go 原生库（`libasl.engine.so` 或 `libasl.sentry.so`）之前将进程设为可转储。
  - zygote 对既非 debuggable 也非 profileable 的进程默认关闭 dumpable，会导致 `/proc/self/auxv` 不可读，使 Go 与 gVisor 无法取得 vDSO 和 `AT_HWCAP`。
  - 缺失 `AT_HWCAP` 时，glibc 与 V8 会退化为 `LDXR`/`STXR` 独占循环并失去 AES/CRC 指令。安全影响见[安全模型](../../architecture/security.md)。
- **重要绑定与交付顺序**：
  - Supervisor 以 `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 发起绑定，API 29+ 经后台 `Executor` 回调以避免阻塞主线程。Sentry 同样对 `executor` 及可选 `graphics`/`tpm` 子进程持有 `BIND_IMPORTANT` 连接，用于共享资源回收前的死亡确认。
  - 连接建立后，Supervisor 先调用 `EmployeeControl.attachHost` 交付专属 `EmployeeHost`（框架内部在 Supervisor 重启认养时自动重放活跃 `ForegroundLease`），再提交 `READY` 状态并返回 endpoint。
  - 角色的首次业务初始化（如 `SentryControl.initialize`、engine 启动 `dockerd`）均在拿到 host 之后执行。
- **自身保活（`retainSelf`）**：`engine`、`audio`、`bluetooth`、`codec`、`camera`、`inference`、`sentry`、`graphics`、`tpm` 由 `EmployeeService` 在 `onStartEmployee()` 前建立自身保活绑定。关停时先完成 `EmployeeService.onClose()` 并释放全部残留 `ForegroundLease`，最后才解除自身保活，防止无其他客户端时 AMS 提前销毁 Service。

---

## 认养存活实例

```mermaid
sequenceDiagram
    participant T as 新 Supervisor
    participant P as 存活的顶层 Employee
    participant C as 它的子进程
    T->>P: 无 AUTO_CREATE 观察绑定 + EmployeeControl.connect 核对描述与令牌
    T->>P: 补充 AUTO_CREATE 保活 + attachHost(新 EmployeeHost)
    T->>P: children()
    P-->>T: EmployeeRef[]
    T->>C: 逐个 connect + attachHost，再递归 children()
    T->>T: 退役未认养记录，保留命名 DEAD 记录
    T->>T: 启动未认养的常驻角色，打开就绪门
```

| 规则 | 契约 |
|---|---|
| 只接回存活实例 | 先以不含 `AUTO_CREATE` 的绑定观察已有实例，核对 Binder 与出生描述后，在同一 `ServiceConnection` 上补充 `AUTO_CREATE` 保活；观察阶段不创建替代进程 |
| 沿树认养 | 只从 `READY` 顶层记录出发；子进程必须出现在父进程 `children()` 返回中且父进程与状态匹配。Sentry 返回存活且非退役中的 `executor` 及辅助子进程（`graphics`、`tpm`） |
| 新 host 与初始化分离 | 认养时再次调用 `attachHost` 替换旧 host（Sentry 切给 Go 的 executor 通道，engine 换给 task 运行时），不重复 `initialize` 或启动 `dockerd` |
| 其余记录 | `STARTING` 残缺引导、父进程已死或未被列出的记录一律停止并退役；命名顶层 `DEAD` 记录保留 |
| 无 Binder 时的退役条件 | 仅当公开 AMS 信息同时确认 Service 与对应进程均不存在时才退役；查询不确定或进程仍在时保留占用。连接失效先于死亡回调发布，避免回收链互等 |

Supervisor 死亡期间，存活的 Sentry 感知旧 host Binder 死亡并等待认养：此时无法创建新 executor，已有地址空间继续运行；期间结束的 runsc 容器无法上报退出码，恢复时随认养失败一并清理。

---

## 停止与级联

```mermaid
flowchart TB
    Stop["stopEmployee / EmployeeHost.stop / 父进程死亡"] --> Children["先递归停止全部后代"]
    Children --> Self["持对应 EmployeeControl 发起自终止<br/>保持重要绑定"]
    Self --> Death["对应 EmployeeControl Binder 死亡"]
    Death --> Retire["立即解绑、释放组件"]
    Retire --> Record{"请求停止？"}
    Record -->|是| Delete["删除记录"]
    Record -->|"否，命名非常驻顶层 Employee"| Dead["保留 DEAD 记录与退出码"]
    Record -->|"否，常驻角色"| Restart["按退避重启"]
```

1. **先停后代、保活至死亡**：`EmployeeControl.stop(expectedId)` 是异步请求。Binder 确认死亡前不得释放重要绑定，否则 Android 可能冻结仍在清理的 Employee。
2. **Sentry 子绑定回收**：Sentry 关闭子绑定集合时先封闭新绑定，再请求全部 `executor` 与辅助子进程（`graphics`、`tpm`）自终止，等各自 Binder 死亡后才结束观察作用域；死亡回调负责移除与解绑。
3. **先解绑再退役**：死亡回调先立即 `unbindService`，随后按 `expectedId` 校验删除槽位交接文件，最后执行记录退役与槽位释放，防止 `AUTO_CREATE` 拉起新进程或误删新槽位交接。关闭与解绑均幂等；`stopSelf`、解绑、空闲或超时都不算死亡，未确认终结时保留组件占用。
4. **身份隔离**：`EmployeeControl.stop` 校验 `expectedId` 仅终止出生 ID 匹配的实例；`EmployeeHost.stop` 仅允许停止调用者自己的子进程；绝不依据 executor 自报 PID 查杀其他进程。

### 错误、engine 重启与设备重启

- **错误边界**：普通业务错误经 Binder 返回，不终止 Employee；调用超时或取消才请求停止。`GoException` 经 `BinderRpc` 转为可序列化的 `IllegalStateException`。不同出生参数的重复绑定返回空绑定，不令现有实例崩溃。
- **engine 重启**：`engine` 意外死亡时其全部 Sentry 级联停止。Supervisor 按退避重启 `engine`，`dockerd` 启动后按无 live-restore 语义将容器记为退出并执行重启策略，宿主文件与数据目录不受影响。
- **设备重启**：Supervisor 通过公开 SDK [`Settings.Global.BOOT_COUNT`](https://developer.android.com/reference/android/provider/Settings.Global#BOOT_COUNT) 区分设备重启与同次启动内重连。值变化时在同一 Room 事务中清空 `employees` 表（保留宿主文件元数据）并清理 `noBackupFilesDir/employee-slots/` 交接目录，登记新 `BOOT_COUNT` 并启动常驻服务；读取失败直接报错。
- **停止后的 runsc 容器**：容器 init 退出时 Sentry 经 `EmployeeHost.exited` 上报退出码、通知 `SentryListener`，待 executor 停止后自终止。runsc 容器保留命名 `DEAD` 记录供 `state`/`list`/`wait` 查询（未上报前死亡记 `137`），`runsc delete` 删除记录但不清除共享宿主文件属性。memfd 在最后 FD 与映射释放后由内核回收。

---

## 空闲 executor 复用池

**每个 `AddressSpace` 在 Android 中由一个 `executor` Employee 承载，并非新角色。** `Release` 经整窗 `munmap` 清理 guest 映射后，在最后一个 `ContextSlot` 引用释放时将存活 `AddressSpace` 放回 `available` 空闲池供复用，按自适应容量目标与两级空闲淘汰管理，不预启动实例。

```mermaid
stateDiagram-v2
    [*] --> Active: 按需出生
    Active --> Cleaning: Release
    Cleaning --> Idle: 全部 Context 释放且清理成功
    Idle --> Active: 同 Sentry 再次借出
    Cleaning --> Retiring: 清理失败 / 死亡 / 关闭
    Idle --> Retiring: 超目标 / 空闲超时 / 组件压力 / 容器停止
    Active --> Retiring: 死亡 / 停止
    Retiring --> Dead: 对应 EmployeeControl Binder 死亡与资源释放
    Dead --> [*]
```

### 池策略与清理边界

| 维度 | 契约与参数（`runtime/sentry/go/pkg/sentry/platform/asl/pool.go`） |
|---|---|
| 所有权 | 每个 Sentry 独立池；空闲 `executor` 仍占 512 槽位之一与重要绑定，不跨容器、不改角色复用 |
| 自适应目标 | 保留目标为 `clamp(ceil(peak / 2), 1, 8)`（单父进程串行 `fork+exec` 时 `peak=3` 保留 2 个）；归还时已达目标则转入异步退役队列（深度 64，串行执行） |
| 两级超时淘汰 | 池非空时挂 `45 s` 单次定时器：到期退役空闲满 `45 s` 的实例，最热实例保留至 `90 s`；`active > 0` 时按 `max(active, peak / 2)` 衰减 `peak` 并裁撤超额实例，池空时置 `peak = active` |
| 保留与清理 | 保留 `EmployeeId`、地址窗口、线程与 seccomp、共享协议区、NDK Binder 与闲置映射文件引用（见[映射文件协议](../ipc/executor-channel.md#映射文件协议与闲置缓存)）；清理 guest 映射、翻译入口与寄存器/TLS/信号。整窗 `unmap` 同步释放 L1 Arena、跳转表叶与堆页，热代码按需从共享 L2 回填，详见[L1 Arena 与回收](../execution/cache-and-coherence.md#取码l1-arena-与-l2-持久缓存) |
| 热路径零管理开销 | `Active`/`Cleaning`/`Idle`/`Retiring` 仅维护在 Sentry 内存，借出/归还不调 Supervisor、不写 Room、不重新 `attach`；`SentryControl.executorUsage()` 按需返回快照 |
| 压力与关闭 | 槽位耗尽时 Supervisor 调 `EmployeeControl.trim()`，Sentry 取出全部 `Idle` 实例并在锁外走正常退役；容器关闭先封池再退役全部实例，最后销毁平台 MemoryFile |
| 进程显示名与优先级 | 清理期保留最后 guest 名，进入 `available` 时异步发布 `swapper` 并重置 nice 为 `baseNice`；再次承载 guest 后按注册顺序选代表 ThreadGroup 发布新名与优先级偏移（`vfork`/`CLONE_VM` 子进程不抢占存活代表） |

### 最终退役

空闲借出与归还沿用引用计数与 `available` 列表；关闭、组件压力、超目标/超时或清理失败才进入最终退役：

1. **终止对端**：最后一个 Context 引用释放后，Go 关闭[终止 pipe](../ipc/executor-channel.md#执行端信号-pipe) 的最后写端触发内核发 `SIGKILL`，关闭持有的执行端 procfs 只读 FD，取消在途观察并释放 NDK `AIBinder*`（`IExecutor`）。
2. **确认 Binder 死亡**：
   - `SpawnedExecutor.Detach` 通过 Sentry 持有的 `ServiceBinding` 等待对应 `EmployeeControl` Binder 死亡；若失败发生在 `attach` 完成前（终止 pipe 尚未武装），则走 `Abort` 先调 `EmployeeHost.stop` 再等死亡。
   - 控制连接断开、发 `SIGKILL`、关闭 FD、解绑或超时均不能代替 Binder 死亡确认。
   - 若死亡确认失败，Sentry 跳过协议区 `munmap` 与 `MemoryFile.DecRef` 并标记保留私有 `MemoryFile`，严禁复用未确认死亡的共享分配，也不在容器关闭时提前销毁它。
3. **释放共享页**：Binder 死亡确认后，Go 等待控制观察者与文件回收协程退出，再释放映射文件引用与单一连续 `ProtocolBytes` 共享协议区的 MemoryFile 分配。`executor` 整进程退出不等待执行线程 join，持久缓存仅发布完整事务。
4. **不确定引导保护**：若 `Spawn` 结果不确定、未取得可确认死亡的 Binder，Sentry 将已可能交付的协议区分配保留至自身进程终结，且不提前销毁仍有未确认持有者的私有 MemoryFile。

验收项见[测试](../../testing/overview.md#employee-与空闲-stub)。
