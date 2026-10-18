# stub 与 executor 复用

[文档目录](../README.md)

**stub 是 systrap 的原 subprocess 承载空间，在 Android 中由一个 Worker/executor 承载；不是第三类进程或新角色。**

上游 Release 撤销非 stub 映射，最后一个 context 引用释放后把存活 subprocess 放进 available，newSubprocess 优先取回。available 不限制空闲数量，Android 接入保持同样策略。创建其他 stub 的 source stub 是另一概念；这里仅保留使用后空闲的 executor，不预启动实例。[原 Release/newSubprocess](../../third_party/gvisor/pkg/sentry/platform/systrap/subprocess.go)、[原池](../../third_party/gvisor/pkg/sentry/platform/systrap/subprocess_pool.go)

```mermaid
flowchart TB
    Need["NewAddressSpace"] --> Idle{"本 sentry 池有空闲 stub？"}
    Idle -->|"有"| Use["原 subprocess / executor 再用"]
    Idle -->|"无"| Birth["Supervisor → WorkerManager<br/>新 Executor / 一次 attach"]
    Birth --> Use
    Use --> Guest["MapFile / guest 执行"]
    Guest --> Clean["原 Release / unmap"]
    Clean --> Refs["全部 context 引用释放"]
    Refs --> Keep{"存活、初始化完成、池开放？"}
    Keep -->|"是"| Return["归还本 sentry 空闲池"]
    Keep -->|"否"| Stop["撤销终止 pipe / SIGKILL 原实例"]
    Stop --> Death["等待原 Worker Binder 死亡"]
    Death --> Free["回收共享分配"]
```

| 边界 | 目标 |
|---|---|
| 所有权 | 每个 sentry/platform 独立池；executor 固定属于该 sentry，不跨容器、不跨角色复用活进程 |
| 规模 | 活跃实例按需求创建；清理完成的存活实例全部进入 available，不另设空闲数量或保留时长限制；仍占用统一的 512 个 Worker 组件 |
| 保留 | WorkerId、角色、出生配置、窗口、线程及已安装 seccomp、原共享区、本容器 D-Bus |
| 清理 | guest 映射/FD、派生索引、旧 JIT/返回提示、寄存器/TLS/信号；新 context 沿原初始化恢复完整现场 |
| 机制 | 原 unmap/mprotect 与执行端范围失效/generation；不扫描全窗口，不逐字节比较 |
| 存储/调度 | Active/Cleaning/Idle/Retiring 在 sentry 内存，借出/归还不调用 Supervisor、不写 Room、不重新 attach |

“空闲”表示暂无 guest MemoryManager；这个进程仍活着、仍占 Worker 组件、仍有重要绑定和 PSS。池与子绑定生命周期必须一致，不能因为进入 available 就释放组件。清理无法证明完整、控制链不确定或死亡时直接退役，不新增 reset/ACK/内核通知/共享字段。

```mermaid
stateDiagram-v2
    [*] --> Active: 按需出生
    Active --> Cleaning: 原 Release
    Cleaning --> Idle: 全部 context 释放且清理成功
    Idle --> Active: 同 sentry 再用
    Cleaning --> Retiring: 错误 / 死亡 / 关闭
    Idle --> Retiring: 容器停止 / 组件压力
    Active --> Retiring: 原死亡或停止路径
    Retiring --> Dead: 实际死亡与资源释放
    Dead --> [*]
```

```mermaid
flowchart TB
    Full["Worker 组件耗尽"] --> C["SupervisorCoordinator"]
    C --> S["可信 ISentry.trimIdleExecutors"]
    S --> Drain["池锁内仅取出 idle，锁外正常退役"]
    Drain --> Death["WorkerManager 等实际死亡"]
    Death --> Retry["重新申请空组件"]
```

组件压力只触发一次有界回收/重试，没有周期扫描线程，不终止活跃 guest，不把别的容器空闲 executor 改角色或改归属。trimIdleExecutors 是 Supervisor 到 sentry 的管理方法，不交给 executor，不改变原 systrap 协议。退役遵循[原实例停止顺序](lifecycle.md#停止与删除)，原 Binder 死亡后才释放组件。清理后池仍可正常使用；仍无空组件时返回明确资源不足。

[ExecutorPressureTest](../../app/src/androidTest/java/com/github/rosetta/app/ExecutorPressureTest.kt) 连续三轮创建六个并发 exec，核对全部原 Worker ID 与 Binder 复用、六个空闲实例保留、容器删除后原 Binder 全部死亡。压力验证占满启动记录的组件预留，保留一个真实 active 和六个 idle executor，再启动另一容器；验证全部 idle 死亡后其组件可被新实例使用，原 active 继续运行、暂停/恢复，原池后续仍可借出/归还。预留压力不等同于同时运行组件池上限数量的进程。

容器关闭先封池、阻止新借出/归还，停止 guest、退役所有 idle/active 实例，最后销毁平台 MemoryFile 并终结 sentry。executor 的进程资源由内核回收，共享磁盘包保留供其他实例复用。Supervisor 更替保留存活 sentry 的原池；sentry 死亡时回收其全部 executor，不把池迁移到新 sentry。

保留量随本容器实际并发峰值增长，成本是这些空闲进程的内存、线程、FD 与组件占用；组件压力、原进程死亡或容器关闭时回收。重复并发负载可省去再次 AMS/ART 出生与原生引导，原有 unmap/失效、上下文恢复与执行交接仍然发生；持续计算的翻译指令成本不因空闲保留策略下降。测首次出生、池命中、unmap/失效、回收阶段，验证同 PC 新代码、旧映射/FD/提示不可用、停止无残留；再复验 wait/sigstop。

## 最终退役

空闲借出/归还沿上游引用计数和 available 列表；关闭、压力回收或失败时才最终退役。最后一个地址空间/Context 引用释放后，Go 关闭[终止 pipe](../ipc/executor-signals.md)的最后写端，内核以 SIGKILL 终止绑定的原进程，同时关闭控制连接取消在途等待。随后 `AddressSpaceProxy.Detach` 复用 Sentry 所持 `ServiceBinding` 等待原 IWorker Binder 死亡；重要绑定与死亡观察保留到这一时刻。已被死亡回调移除的实例仍须核对原 Binder 已死亡。

Binder 死亡确认后，Go 等控制连接观察者与文件回收 goroutine 退出，再释放映射文件引用、共享栈、context queue、ThreadContext 区和 syscall 消息的 MemoryFile 分配。控制连接断开只表示会话不可继续，不能作为共享页可复用的证明；发送 SIGKILL、关闭 FD、超时或解绑也不能代替死亡确认。确认失败时 Sentry 终止，禁止继续复用这些分配。

executor 的整进程退出不等待 Rust `Engine.stop` 的线程 join。guest 文件系统与 I/O 由 Sentry/Gofer 负责；DBT 缓存允许丢弃未发布结果，完整包和用量通过 SQLite 事务发布，见[缓存并发](../storage/cache/concurrency.md)。管理端 `IWorker.stop` 同样沿 WorkerService 自终止路径结束 executor，角色 close 不等待原生引擎收尾。

若 Spawn 调用结果不确定、systrap 尚未取得可确认死亡的原 Binder，Sentry 不复用已可能交付的 syscall 引导分配（每次 8 KiB），保留到 Sentry 进程终结。这种情况下平台不提前销毁仍有未确认持有者的私有 MemoryFile。撤销 pipe 与控制连接仍负责终止对端；该失败路径不增加重连、替代实例或共享协议字段。本地交付前失败、以及已确认原 Binder 死亡的引导失败正常释放分配。
