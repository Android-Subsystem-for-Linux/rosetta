# Employee 生命周期与空闲 executor 复用

[文档目录](../../README.md) · [进程树与服务架构](architecture.md) · [asl 执行平台](../kernel/asl-platform.md) · [Executor 通道](../ipc/executor-channel.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/process/` · `framework/container/kotlin/` · `runtime/sentry/kotlin/` · `runtime/executor/kotlin/` · `runtime/sentry/go/pkg/sentry/platform/asl/`

这套生命周期机制要同时守住三条底线：不让 Android 系统在后台悄悄冻结或杀掉活跃容器；即使 `:supervisor` 进程自己崩溃重启，正在运行的容器也能无缝接管而不中断；绝不提前回收还在清理中的进程槽位。**因此，Supervisor 始终以 `BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 绑定每个 Employee 并持久化出生记录；除 `executor` 外，其余 9 类 Employee 都声明 `retainSelf = true` 以熬过 Supervisor 重启。** 任何一个 Employee 只有在对应的 `EmployeeControl` Binder 确认死亡后，框架才会释放它占用的 512 虚拟槽位；Supervisor 重启时会沿进程树认养存活实例并自动重放活跃的前台服务（FGS）租约，绝不另建替代进程。

```mermaid
flowchart TB
    Sup["Supervisor · EmployeeTree"] -->|"Persistent 常驻"| Perm["engine"]
    Sup -->|"SharedSingleton 按需单例"| Single["audio · bluetooth · codec · camera · inference"]
    Sup --> RS["sentry（runsc 命名容器）"]
    Perm --> S["sentry（docker 容器）"]
    S --> Pool["stub available 空闲复用池"]
    S -.-> Sub["可选具名子进程：graphics · tpm"]
    Pool --> E["executor"]
    RS --> E2["executor"]
    E --> Stop["停止 Employee 或实例自终止"]
    Stop --> Keep["清理期间保持重要绑定"]
    Keep --> Death["对应 EmployeeControl Binder 死亡"]
    Death --> Unbind["立即解绑并删槽位交接"]
    Unbind --> Free["释放槽位 · 停止后代"]
```

---

## 启动

从拉起 `:supervisor` 到业务 Employee 进入 `READY` 对外提供服务，启动链路按以下契约与顺序推进：

| 启动环节 | 契约与顺序 |
|---|---|
| 前台服务保活 | `SupervisorService` 每次进入 `onStartCommand` 都会先同步调用 `SupervisorFgsController.ensureForeground()`，再返回 `START_STICKY`，防止新的前台启动请求把已经生效的动态 FGS 类型（`microphone`/`camera`/`connectedDevice`）覆盖回纯 `specialUse`；初始化工作由就绪门统一协调 |
| 可转储状态（`PR_SET_DUMPABLE`） | `EmployeeService` 默认将 `enableDumpable` 设为 `false`，因此 8 类不加载 Go 的 Employee 保持不可转储；唯独加载 Go 原生库的 `SentryService` 与 `EngineService` 覆写为 `enableDumpable = true`，在 `onCreate` 中设为可转储。原因在于 zygote 对非 debuggable/profileable 进程默认关闭 dumpable，会让 `/proc/self/auxv` 不可读，导致 Go 和 gVisor 拿不到 vDSO 与 `AT_HWCAP`（缺少它们会让 glibc/V8 退化为慢速独占循环，并丢掉 AES/CRC 硬件指令）；相关安全影响见[安全模型](../../architecture/security.md) |
| 重要绑定与 `attachHost` | Supervisor 以 `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 发起绑定（API 29+ 通过后台 `Executor` 接收回调，避免阻塞主线程）。连上后先调 `EmployeeControl.attachHost` 交付专属 `EmployeeHost`（重启认养时会自动重放活跃的 `ForegroundLease`），再把状态提交为 `READY` 并返回 endpoint。首次业务初始化（`SentryControl.initialize`、`engine.Start`）都在拿到 host 之后才执行 |
| 自身保活（`retainSelf`） | 除 `executor` 外，其余 9 类 Employee 都会在 `onStartEmployee()` 之前建立自身保活绑定。关停时先完成 `onClose()` 并释放所有残留的 `ForegroundLease`，最后才解除自身保活，防止没有外部客户端时 AMS 提前销毁 Service。Sentry 对自己的子进程同样持有 `BIND_IMPORTANT` 连接，确保资源回收前能收到真实的死亡确认 |

---

## 认养存活实例

如果 `:supervisor` 进程意外崩溃后被系统重新拉起，它不能粗暴地把数据库里记录的旧进程全部当成已死重开（那样会把正在运行的容器打断）。相反，新 Supervisor 会先“只观察、不新建”，沿进程树把真正存活的实例逐层认养回来：

```mermaid
sequenceDiagram
    participant T as 新 Supervisor
    participant P as 存活顶层 Employee
    participant C as 子进程 Employee
    T->>P: 无 AUTO_CREATE 观察绑定 + EmployeeControl.connect 核对描述与令牌
    T->>P: 补充 AUTO_CREATE 保活 + attachHost 交付新 EmployeeHost
    T->>P: children()
    P-->>T: EmployeeRef[]
    T->>C: 逐个 connect + attachHost，再递归 children()
    T->>T: 退役未认养记录，保留命名 DEAD 记录
    T->>T: 启动未认养的常驻 Employee，打开就绪门
```

| 规则 | 契约 |
|---|---|
| 只接回存活实例 | 先发起不带 `AUTO_CREATE` 的观察绑定，确认对方确实活着并核对 Binder 与出生描述一致后，再在同一个 `ServiceConnection` 上补充 `AUTO_CREATE` 保活；观察阶段绝不拉起替代进程 |
| 沿树认养 | 认养只从 `READY` 状态的顶层记录开始；子进程必须出现在父进程 `children()` 返回的列表里，且父进程与状态完全匹配。Sentry 只会上报存活且不在退役中的 `executor` 与辅助子进程（`graphics`、`tpm`） |
| 换 host 不重初始化 | 认养时再次调用 `attachHost` 替换掉旧 host（Sentry 会把新 host 切换给 Go 侧的 executor 通道，engine 则切换给 task 运行时），绝不重复执行 `initialize` 或重启 `dockerd` |
| 残缺与失效记录 | 停在 `STARTING` 的残缺引导记录、父进程已死的记录，或未被父进程列出的孤儿记录，一律停止并退役；命名的顶层 `DEAD` 记录照常保留 |
| 无 Binder 时的退役门槛 | 拿不到 Binder 时，只有公开的 AMS 信息同时确认“该 Service 不存在”且“对应进程也不存在”才允许退役；只要查询不确定或进程仍在，就继续保留槽位占用。此外，连接失效会先于死亡回调发布，避免回收链互相干等 |

在 Supervisor 死亡到恢复的空窗期，存活的 Sentry 会感知到旧 host Binder 断开并原地等待认养：这段时间虽然不能创建新的 `executor`，但已经建好的地址空间可以照常运行；空窗期内结束的 runsc 容器无法上报退出码，会在恢复认养失败时一并清理。

---

## 停止与级联

停掉一个进程最容易踩两个坑：一是父进程先死了留下失控孤儿，二是进程还在清理文件就被 Android 冻结，或者还没彻底退出就被新进程抢走了槽位。因此停止与级联严格遵循“先停后代、保活到死、先解绑再释放槽位”的顺序：

```mermaid
flowchart TB
    Stop["stopEmployee · EmployeeHost.stop · 父进程死亡"] --> Children["先递归停止全部后代"]
    Children --> Self["持对应 EmployeeControl 发起自终止并保持重要绑定"]
    Self --> Death["对应 EmployeeControl Binder 死亡"]
    Death --> Retire["立即解绑 · 按 ID 删槽位交接 · 释放槽位"]
    Retire --> Record{"是否主动请求停止？"}
    Record -->|"是"| Delete["删除记录"]
    Record -->|"否：命名非常驻顶层"| Dead["保留 DEAD 记录与退出码"]
    Record -->|"否：常驻 Employee"| Restart["按退避策略重启"]
```

1. **先停后代、保活至死亡**：`EmployeeControl.stop(expectedId)` 只是异步通知对方自终止。在对应的 Binder 确认死亡之前，绝不能提前放开重要绑定，否则 Android 可能把正在做收尾清理的 Employee 冻结掉。
2. **Sentry 子绑定回收**：Sentry 关闭子绑定集合时会先禁止新增绑定，再通知所有 `executor` 和辅助子进程自终止，一直等到各自的 Binder 确认死亡后才结束观察作用域。
3. **先解绑再退役**：收到死亡回调后，先立刻执行 `unbindService`（防止 `AUTO_CREATE` 顺手又拉起一个新进程），再按 `expectedId` 核对后删除槽位交接文件（防止误删新进程的交接文件），最后才退役记录并释放槽位。关闭与解绑都是幂等的；`stopSelf`、解绑、空闲或超时都不能当成已经死亡。
4. **身份隔离**：`EmployeeControl.stop` 会校验 `expectedId`，只终止匹配该出生 ID 的实例；`EmployeeHost.stop` 只允许停调用者自己的子进程；绝不根据 `executor` 自报的 PID 去查杀其他进程。

### 错误、engine 重启与设备重启

- **错误边界**：普通业务错误通过 Binder 原样返回给调用方，不会终止 Employee（`GoException` 通过 `BinderRpc` 映射为 `IllegalStateException`）；只有调用超时或被取消时才会请求停止进程。出生参数不匹配的重复绑定只返回空绑定，不会把现存实例搞崩。
- **engine 重启**：`engine` 意外死亡时，它名下的全部 Sentry 会级联停止。随后 Supervisor 按退避策略重启 `engine`，`dockerd` 按无 live-restore 语义把之前运行中的容器标记为已退出并按重启策略处理，宿主文件与数据目录不受影响。
- **设备重启**：Supervisor 通过公开 SDK 的 `Settings.Global.BOOT_COUNT` 来区分“设备重启了”还是“同一次开机内的进程重连”。一旦发现值变了，就在同一个 Room 事务里清空 `employees` 表、清理 `no_backup/employee-slots/` 交接目录、写下新的 `BOOT_COUNT` 并拉起常驻 Employee；如果读取失败就直接报错。
- **停止后的 runsc 容器**：容器 init 进程退出时，Sentry 通过 `EmployeeHost.exited` 上报退出码并通知 `SentryListener`，等名下所有 `executor` 都停掉后再自终止。runsc 容器会保留命名的 `DEAD` 记录供 `state`/`list`/`wait` 查询（没来得及上报就死了的记为 `137`）；`runsc delete` 会删除这条记录，但不会清除共享宿主文件的元数据属性。

---

## 空闲 executor 复用池

容器里跑 shell 脚本或编译程序时，会非常频繁地执行 `fork + exec` 创建和销毁进程。如果每次都找 Android 重新拉起一个新的 `executor` 进程，延迟会很高。**在 Android 上，每个 guest `AddressSpace` 都由一个 `executor` Employee 承载（它不是新的 `EmployeeType`）。** 当某个 `AddressSpace` 执行 `Release` 时，系统会通过整窗 `munmap` 把 guest 内存映射清干净；等最后一个 `ContextSlot` 引用也释放后，这个干干净净的 `executor` 不会被马上杀掉，而是放回同一个 Sentry 的 `available` 空闲池里留作下次直接借用。复用池按自适应容量目标和两级超时淘汰自动伸缩，不会预先冷启动空闲实例。

```mermaid
stateDiagram-v2
    [*] --> Active: 按需出生
    Active --> Cleaning: Release
    Cleaning --> Idle: 全部 Context 释放且清理成功
    Idle --> Active: 同 Sentry 再次借出
    Cleaning --> Retiring: 清理失败 / 死亡 / 关闭
    Idle --> Retiring: 超目标 / 空闲超时 / 槽位压力 / 容器停止
    Active --> Retiring: 死亡 / 停止
    Retiring --> Dead: 对应 EmployeeControl Binder 死亡与资源释放
    Dead --> [*]
```

### 池策略与清理边界

| 维度 | 契约与参数（`runtime/sentry/go/pkg/sentry/platform/asl/pool.go`） |
|---|---|
| 所有权 | 每个 Sentry 维护自己独立的池子；空闲 `executor` 依然占着 512 槽位之一和重要绑定，不会跨容器复用，也不会改作其他 `EmployeeType` |
| 自适应目标 | 池子保留目标为 `clamp(ceil(peak / 2), 1, 8)`（例如单父进程串行 `fork+exec` 时 `peak=3`，池子会保留 2 个）；归还时如果空闲数已经达到目标，就转入异步退役队列（深度 64，串行退役） |
| 两级超时淘汰 | 只要池子非空，就会挂一个 `45 s` 单次定时器：到期时退役空闲满 `45 s` 的实例，但最热的实例会多保留到 `90 s`。当 `active > 0` 时按 `max(active, peak / 2)` 衰减 `peak` 并裁掉多出来的实例；池子变空时把 `peak` 重置为 `active` |
| 保留与清理 | 放回池子时保留 `EmployeeId`、地址窗口、执行线程与 seccomp、共享协议区、NDK Binder 与[闲置映射文件引用](../ipc/executor-channel.md#映射文件协议与闲置缓存)；彻底清理 guest 映射、翻译入口、寄存器、TLS 与信号状态。整窗 `munmap` 还会同步释放 L1 Arena、跳转表叶与 16 KiB 子页状态（详见[缓存与代码一致性](../execution/cache-and-coherence.md)与[子页虚拟化](../execution/subpage-virtualization.md#layer-2-executor-子页内存与别名池)） |
| 热路径零管理开销 | `Active`/`Cleaning`/`Idle`/`Retiring` 状态只维护在 Sentry 内存里，借出和归还都不调 Supervisor、不写 Room、也不用重新 `attach`；`SentryControl.executorUsage()` 按需返回统计快照 |
| 压力与关闭 | 512 槽位耗尽时 Supervisor 会调用 `EmployeeControl.trim()`，Sentry 取出全部 `Idle` 实例并在锁外正常退役；容器关闭时会先封池、退役所有实例，最后才销毁平台的 `MemoryFile` |
| 显示名与优先级复位 | 进池时会异步把进程显示名改为 `swapper`，并把 nice 值复位回 `baseNice`；下次重新承载 guest 进程时，再按注册顺序选代表 ThreadGroup 发布新名字与正向降权偏移（策略见 [asl 执行平台](../kernel/asl-platform.md#进程模型池化与自适应轮询)） |

### 最终退役

无论是容器关闭、512 槽位吃紧、超出容量目标/空闲超时，还是整窗清理失败，决定淘汰的 `executor` 都会走完以下三步退役流程：

1. **终止对端**：等最后一个 Context 引用释放后，Go 侧关闭[终止 pipe](../ipc/executor-channel.md#执行端信号-pipe) 的最后一个写端以触发内核 `SIGKILL`，同时关闭持有的执行端 procfs 只读 FD、取消进行中的观察协程，并释放 NDK `AIBinder*`（`IExecutor`）。
2. **确认 Binder 死亡**：`SpawnedExecutor.Detach` 通过 Sentry 持有的 `ServiceBinding` 等待对应的 `EmployeeControl` Binder 死亡（如果失败发生在 `attach` 完成之前，则走 `Abort` 路径先调 `EmployeeHost.stop` 再等死亡）。控制连接断开、发出 `SIGKILL`、关闭 FD、解绑或超时，都不能替代真正的 Binder 死亡确认。
3. **释放共享页与不确定保护**：确认 Binder 已经死亡后，Go 侧先等控制观察者与文件回收协程退出，再释放映射文件引用与 `ProtocolBytes` 共享协议区的 `MemoryFile` 分配。如果死亡确认失败，或者 `Spawn` 结果不确定、没拿到可确认死亡的 Binder，Sentry 会跳过 `munmap` 与 `DecRef`，把私有 `MemoryFile` 一直保留到自身进程退出，绝不复用未确认死亡的共享内存分配。

相关验证入口见[测试总览](../../testing/overview.md)与[统一验收契约](../../testing/validation.md)。
