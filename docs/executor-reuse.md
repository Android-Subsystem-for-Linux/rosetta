# stub 与 executor 复用

[生命周期](process-lifecycle.md) · [记录](process-records.md) · [systrap](systrap-audit.md)

**stub 是 systrap 的原 subprocess 承载空间，在 Android 中由一个 Worker/executor 承载；不是第三类进程或新角色。**

上游 Release 撤销非 stub 映射，最后一个 context 引用释放后把存活 subprocess 放进 available，newSubprocess 优先取回。创建其他 stub 的 source stub 是另一概念；这里仅保留使用后空闲的 executor，不预启动实例。[原 Release/newSubprocess](../third_party/gvisor/pkg/sentry/platform/systrap/subprocess.go)、[原池](../third_party/gvisor/pkg/sentry/platform/systrap/subprocess_pool.go)

```mermaid
flowchart TB
    Need["NewAddressSpace"] --> Idle{"本 sentry 池有空闲 stub？"}
    Idle -->|"有"| Use["原 subprocess / executor 再用"]
    Idle -->|"无"| Birth["Supervisor → WorkerManager<br/>新 Executor / 一次 attach"]
    Birth --> Use
    Use --> Guest["MapFile / guest 执行"]
    Guest --> Clean["原 Release / unmap"]
    Clean --> Refs["全部 context 引用释放"]
    Refs --> Keep{"存活、池开放、有空位？"}
    Keep -->|"是"| Return["归还本 sentry 空闲池"]
    Keep -->|"否"| Stop["终止原 executor / 确认死亡"]
```

| 边界 | 目标 |
|---|---|
| 所有权 | 每个 sentry/platform 独立池；executor 固定属于该 sentry，不跨容器、不跨角色复用活进程 |
| 规模 | 初始最多 1 个空闲实例；活跃实例按需求创建，超过空闲上限正常退役 |
| 保留 | WorkerId、角色、出生配置、窗口、线程及已安装 seccomp、原共享区、本容器 D-Bus |
| 清理 | guest 映射/FD、派生索引、旧 JIT/返回提示、寄存器/TLS/信号；新 context 沿原初始化恢复完整现场 |
| 机制 | 原 unmap/mprotect 与执行端范围失效/generation；不扫描全窗口，不逐字节比较 |
| 存储/调度 | Active/Cleaning/Idle/Retiring 在 sentry 内存，借出/归还不调用 Supervisor、不写 Room、不重新 attach |

“空闲”表示暂无 guest MemoryManager；这个进程仍活着、仍占 Worker 组件、仍有重要绑定和 PSS。池与子绑定生命周期必须一致，不能因为进入 available 就释放组件。清理无法证明完整、控制链不确定或死亡时直接退役，不新增 reset/ACK/内核通知/共享字段。

```mermaid
stateDiagram-v2
    [*] --> Active: 按需出生
    Active --> Cleaning: 原 Release
    Cleaning --> Idle: 全部 context 释放且有空位
    Idle --> Active: 同 sentry 再用
    Cleaning --> Retiring: 错误 / 池满 / 关闭
    Idle --> Retiring: 容器停止 / 组件压力
    Active --> Retiring: 原死亡或停止路径
    Retiring --> Dead: 实际死亡与资源释放
    Dead --> [*]
```

```mermaid
flowchart LR
    Full["Worker 组件耗尽"] --> C["SupervisorCoordinator"]
    C --> S["可信 ISentry.trimIdleExecutors"]
    S --> Drain["池锁内仅取出 idle，锁外正常退役"]
    Drain --> Death["WorkerManager 等实际死亡"]
    Death --> Retry["重新申请空组件"]
```

组件压力只触发一次有界回收/重试，没有周期扫描线程，不终止活跃 guest，不把别的容器空闲 executor 改角色或改归属。trimIdleExecutors 是 Supervisor 到 sentry 的管理方法，不交给 executor，不改变原 systrap 协议。退役先释放该实例的实际保活绑定，再按 IWorker 生命周期自终止/确认死亡，避免 AUTO_CREATE 重建旧身份。清理后池仍可正常使用；仍无空组件时返回明确资源不足。

[ExecutorPressureTest](../app/src/androidTest/java/com/github/rosetta/app/ExecutorPressureTest.kt) 占满启动记录的组件预留，保留真实 active/idle executor，再启动另一容器；验证 idle 死亡后其组件可被新实例使用，原 active 继续运行、暂停/恢复，原池后续仍可借出/归还。预留压力不等同于同时运行组件池上限数量的进程。

容器关闭先封池、阻止新借出/归还，停止 guest、退役所有 idle/active 实例，等待线程/共享区引用退出，最后销毁平台 MemoryFile、关闭缓存并终结sentry。Supervisor 更替保留存活 sentry 的原池；sentry 死亡时回收其全部 executor，不把池迁移到新 sentry。

成本是每个容器最多一个空闲进程的 PSS，收益是减少 AMS/ART/原生引导。测首次出生、池命中、unmap/失效、回收阶段，验证同 PC 新代码、旧映射/FD/提示不可用、停止无残留；再复验 wait/sigstop。
