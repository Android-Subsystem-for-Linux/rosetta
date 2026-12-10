# 空闲 executor 复用

[文档目录](../../README.md) · [生命周期](lifecycle.md) · [systrap 副本](../kernel/systrap.md) · [术语表](../../guide/glossary.md)

**stub 是 systrap 的原 subprocess 承载空间，在 Android 中由一个 Worker/executor 承载；不是第三类进程或新角色。**

上游 Release 撤销非 stub 映射，最后一个 context 引用释放后把存活 subprocess 放进 available，newSubprocess 优先取回。available 按下面的自适应目标保留，Android 接入在此基础上增加空闲回收。创建其他 stub 的 source stub 是另一概念；这里仅保留使用后空闲的 executor，不预启动实例。

[原 Release/newSubprocess](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/platform/systrap/subprocess.go)、[原池](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/platform/systrap/subprocess_pool.go)

```mermaid
flowchart TB
    N["需要 guest 地址空间"] --> I{"本 Sentry 有空闲 executor？"}
    I -->|有| U["复用原实例"]
    I -->|无| B["经 IWorkerHost 创建子 Worker 并引导"]
    U --> G["映射文件并执行 guest"]
    B --> G
    G --> C["释放 guest 映射与全部 Context 引用"]
    C --> R["清理成功则归还；否则退役"]
```

| 边界 | 目标 |
|---|---|
| 所有权 | 每个 sentry/platform 独立池；executor 固定属于该 sentry，不跨容器、不跨角色复用活进程 |
| 规模 | 活跃实例按需求创建；清理完成的存活实例按自适应目标保留，目标为并发峰值的一半向上取整（下限 1、上限 4，保证单父进程串行 fork+exec 的 peak=3 保留 2 个空闲实例），超出目标的实例在归还时立即退役；空闲实例满 45 s 退役，最近归还的一个保留到 90 s，池清空后峰值归零；仍占用统一的 512 个 Worker 组件 |
| 保留 | WorkerId、角色、出生配置、窗口、线程及已安装 seccomp、原共享区、本容器 D-Bus；已交付映射文件的闲置引用（见[映射文件](../ipc/mapping-files.md#批量退役与结束)） |
| 清理 | guest 映射、关联的翻译产物入口、寄存器/TLS/信号；整窗 `unmap` 时同时清空执行端 L1 代码区（对未用代码页打洞释放物理页）并通知执行线程清空冷恢复 LRU、执行 `mi_collect(true)` 归还堆页；新 Context 沿初始化路径恢复完整现场，热代码按需从共享 L2 持久缓存回填 |
| 机制 | unmap/mprotect 与执行端代码范围失效；整窗 `unmap`（`addr=0, len>=capacity`）触发整体 L1 回收，无需新增协议字段，不扫描全窗口 |
| 存储/调度 | Active/Cleaning/Idle/Retiring 在 sentry 内存，借出/归还不调用 Supervisor、不写 Room、不重新 attach；`ISentry.executorUsage()` 按需给出快照 |

“空闲”表示暂无 guest MemoryManager；这个进程仍活着、仍占 Worker 组件、仍有重要绑定和 PSS。池与子绑定生命周期必须一致，不能因为进入 available 就释放组件。清理无法证明完整、控制链不确定或死亡时直接退役（[systrap 边界](../kernel/systrap.md#规则)）。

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
    Full["Worker 组件耗尽"] --> C["WorkerTree"]
    C --> S["每个 READY Worker 的 IWorker.trim<br/>Sentry 退役空闲 executor"]
    S --> Drain["池锁内仅取出 idle，锁外正常退役"]
    Drain --> Death["WorkerManager 等实际死亡"]
    Death --> Retry["重新申请空组件"]
```

组件压力只触发一次有界回收/重试，没有周期扫描线程，不终止活跃 guest，不把别的容器空闲 executor 改角色或改归属。`trim` 是 Supervisor 对每个 Worker 的通用管理方法，Sentry 用它退役空闲 executor，其他角色默认不做事；它不改变原 systrap 协议。退役遵循[原实例停止顺序](lifecycle.md#停止与级联)，原 Binder 死亡后才释放组件。清理后池仍可正常使用；仍无空组件时返回明确资源不足。

容器关闭先封池、阻止新借出/归还，停止 guest、退役所有 idle/active 实例，最后销毁平台 MemoryFile 并终结 sentry。executor 的进程资源由内核回收，共享磁盘包保留供其他实例复用。Supervisor 更替保留存活 sentry 的原池；sentry 死亡时回收其全部 executor，不把池迁移到新 sentry。

保留量随本容器实际并发峰值增长：目标是峰值的一半向上取整（下限 1、上限 4；单父进程串行 `fork+exec` 时 `execve` 建新 MM 尚未释放旧 MM，peak 为 3，向上取整保留 2 个空闲实例避免每次退池重建），超出目标的归还在 `put` 时直接退役。池里出现空闲实例后挂 45 s 定时器（只在有空闲实例时存在，不是常驻扫描），到期按实例自身的空闲时长判定：满 45 s 的退役，最热的一个（最近归还的）保留到 90 s；池被清空后峰值归零。任何一次借出都取消定时器。成本是这些空闲进程的内存、线程、FD 与组件占用；组件压力、原进程死亡或容器关闭时仍按原路径回收。重复并发负载可省去再次 AMS/ART 出生与原生引导，原有 unmap/失效、上下文恢复与执行交接仍然发生；持续计算的翻译指令成本不因空闲保留策略下降。验证项见[测试](../../testing/overview.md#worker-与空闲-stub)。

## 进程显示名

清理期间保留最后一个 guest 名称；真正被 available 接收时将期望名称设为 `swapper`，再次承载 guest 后发布新名称。被直接退役的实例不需要改名。一次 MM 的各 ThreadGroup 按注册顺序选代表：普通线程名不参与，vfork/CLONE_VM 子进程不抢占仍存活的代表，代表离开后由剩余组接替。Sentry 在本地址空间内更新期望名，沿 [`SetProcessName`](../ipc/executor-channel.md#setprocessname) 异步交付，不增加借出/归还的 Binder 或数据库调用。

## 最终退役

空闲借出/归还沿上游引用计数和 available 列表；关闭、压力回收或失败时才最终退役。最后一个地址空间/Context 引用释放后，Go 关闭[终止 pipe](../ipc/executor-channel.md#执行端信号-pipe)的最后写端，内核以 SIGKILL 终止绑定的原进程，同时关闭控制连接取消在途等待并释放持有的 NDK `AIBinder*`。随后 `SpawnedExecutor.DetachAsync` 复用 Sentry 所持 `ServiceBinding` 等待原 IWorker Binder 死亡；重要绑定与死亡观察保留到这一时刻。已被死亡回调移除的实例仍须核对原 Binder 已死亡。

Binder 死亡确认后，Go 等控制连接观察者与文件回收 goroutine 退出，再释放映射文件引用、共享栈、context queue、ThreadContext 区和 syscall 消息的 MemoryFile 分配。控制连接断开只表示会话不可继续，不能作为共享页可复用的证明；发送 SIGKILL、关闭 FD、超时或解绑也不能代替死亡确认。确认失败时 Sentry 终止，禁止继续复用这些分配。

executor 的整进程退出不等待执行端线程 join。guest 文件系统与 I/O 由 Sentry/decorfs 负责；执行端持久缓存只发布完整事务，进程被杀时丢弃未发布结果。管理端 `IWorker.stop` 同样沿 WorkerService 自终止路径结束 executor，角色 close 不等待原生引擎收尾。

若 Spawn 调用结果不确定、systrap 尚未取得可确认死亡的原 Binder，Sentry 不复用已可能交付的 syscall 引导分配（每次 8 KiB），保留到 Sentry 进程终结。这种情况下平台不提前销毁仍有未确认持有者的私有 MemoryFile。撤销 pipe 与控制连接仍负责终止对端；该失败路径不增加重连、替代实例或共享协议字段。本地交付前失败、以及已确认原 Binder 死亡的引导失败正常释放分配。
