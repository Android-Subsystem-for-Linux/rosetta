# asl 执行平台

[文档目录](../../README.md) · [Hosted 执行](../execution/hosted.md) · [子页虚拟化](../execution/subpage-virtualization.md) · [Executor 通道](../ipc/executor-channel.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/platform/asl/` · `contracts/abi/go/hosted/` · `runtime/executor/rust/`

**`platform/asl`（`runtime/sentry/go/pkg/sentry/platform/asl`）是容器内核 Sentry 实现的原生 gVisor 执行平台（`platform.Platform`），专门用于对接运行在 Android 上、用 Rust 编写的 Hosted 执行端（`executor`）。** 为了压低系统调用与缺页切换的开销，双方共享一块跨进程的连续内存协议区（定义在 `contracts/abi/go/hosted/wire.go`，总大小 `ProtocolBytes = 0x814000`），通过亲和门铃状态机、无锁票号环和映射通道直接完成客体（guest）执行热路径。进程生命周期管理与文件描述符（FD）传递等低频操作，则由外围的 `IExecutor` NDK Binder 通道和内核信号 pipe 承担（见 [Executor 通道](../ipc/executor-channel.md)）；执行端 Rust 侧的 `RunControl` 与线程许可管理见 [Hosted 执行](../execution/hosted.md)。

```mermaid
flowchart TB
    S["Sentry · platform/asl"]
    W["连续共享协议区（0x814000 · 16 KiB 对齐）：Mapping · DispatchQueue · ContextSlot[4096]"]
    E["executor 进程（Employee · runtime/executor/rust）"]
    T["a64-exec-* 原生执行线程"]
    S <-->|"亲和门铃 · 无锁票号队列 · 双段映射通道"| W
    W <--> E
    S -->|"IExecutor NDK Binder：attach · createThread · filesUpdated · 名称与优先级"| E
    S -->|"非阻塞信号 pipe：SIGCHLD 中断 · SIGKILL 终止"| E
    E --> T
```

---

## 共享内存布局（`contracts/abi/go/hosted`）

协议结构体与常量全部以 `contracts/abi/go/hosted/wire.go` 为唯一定义源。编译期，构建工具 `//tools/hosted-abi` 会自动生成对应的 Rust 常量与字段偏移表并注入 `shim`，双端不需要手写镜像定义。客体虚拟页大小固定为 `GuestPageSize = 4 KiB`，协议区则按 `ProtocolAlign = 16 KiB` 对齐分段，这样无论是 4 KiB 页还是 16 KiB 页的宿主内核，都能直接共用同一套静态二进制接口（ABI）。

| 区间 | 偏移 | 大小 | 权限（Sentry / Executor） | 职责 |
|---|---|---|---|---|
| `MappingRequest` | `0x0000` | 16 KiB | RW / RO | 映射控制请求（`ReqSeq`、`Sysno`、`Args[6]`）。单独占一个 16 KiB 只读段，防止执行端篡改请求 |
| `MappingReply` | `0x4000` | 16 KiB | RW / RW | 映射控制回复（`AckSeq` 含 `MappingSentryWaiting` / `MappingDeadBit` 标志位，以及返回值 `Ret`） |
| `DispatchQueue` | `0x8000` | 36 KiB（下一段对齐至 `0x14000`） | RW / RW | 4 条独立 64 B 缓存行（分别放 `Tail`/`FastPathDisabled`、`Head`、`SleepingThreads`、`WakeSeq`，避免伪共享）+ `Ring[4096]` 无锁票号环 |
| `ContextSlot[4096]` | `0x14000` | 8 MiB | RW / RW | 每个 Context 占 2048 B（按 64 B 缓存行分组），存放门铃与快返载荷、通用寄存器与线程局部存储（TLS）、故障信号载荷以及 528 B 浮点状态 `FPState` |

整个协议区总大小是 `ProtocolBytes = 0x814000` 字节，在 `MemoryFile` 中按 `Align: ProtocolAlign, Phase: 0` 分配。建链时，`IExecutor.attach` 会把它一次性映射到高位逻辑地址区间 `StubStart`（`1 << 47`）至 `StubEnd`（`StubStart + 0x814000`）。之后新建的执行线程直接复用这块共享协议区，不用再逐线程映射共享栈页。

- **4 KiB / 16 KiB 宿主页双兼容与 `ProtectIfMapped`**：初始化时，`asl.New` 会校验客体页大小必须为 `PageSize == 4 KiB`，宿主页大小必须是 `4 KiB` 或 `16 KiB`。`AddressSpace` 实现了 `platform.ProtectIfMappedAddressSpace`，按权限变化方向分路径处理：
  - **纯降权**：通过 `MappingChannel` 发送 `SYS_MPROTECT`（静默跳过未映射空洞，对已映射段按 `entry.protection & newPerms` 交集收窄、绝不新增缺失位，无交集段解除映射，并在区间簿保留逻辑 `PROT_EXEC`）；如果降至 `PROT_NONE`，直接走 `Unmap` 解除映射；
  - **提权或混合权限变更**：由 `mm.MProtect` 走 `MapFile` 重新映射。
  完整的三层 4 KiB / 16 KiB 虚拟化架构见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)。

---

## 亲和门铃状态机与脱绑协议

每个活跃的客体执行上下文（Context）都占有一个 `ContextSlot`（编号 `cid ∈ 0..4094`）。为了省去每次系统调用都要进出全局队列的开销，Sentry 和执行线程通过一个 `Doorbell`（门铃）原子字直接交接状态：高 1 位是等待标记 `WaitBit`，低 31 位表示 11 种状态。只要执行线程与该槽位保持“亲和绑定”，下次恢复执行就能直接敲门铃唤醒原线程，不用重新排队。

```mermaid
stateDiagram-v2
    [*] --> IDLE
    IDLE --> RUN_QUEUED: Sentry 写完整现场并入 DispatchQueue
    RUN_QUEUED --> DONE_SYSCALL_AFFINE: syscall 完成且允许亲和自旋
    RUN_QUEUED --> DONE_SYSCALL_DETACHED: 快速路径关闭 / 队列非空 / 暂停中
    RUN_QUEUED --> DONE_FAULT_AFFINE: 故障完成且允许亲和自旋
    RUN_QUEUED --> DONE_FAULT_DETACHED: 快速路径关闭 / 队列非空 / 暂停中
    DONE_SYSCALL_AFFINE --> RUN_AFFINE_RET: 仅改 X0，原子 CAS 直接交接（热路径）
    DONE_SYSCALL_AFFINE --> RUN_AFFINE_FULL: 改完整现场，原子 CAS 直接交接
    DONE_FAULT_AFFINE --> RUN_AFFINE_FULL: 改完整现场，原子 CAS 直接交接
    DONE_SYSCALL_AFFINE --> DETACHING_SYSCALL: 超时 / 队列非空 / pause / 释放
    DONE_FAULT_AFFINE --> DETACHING_FAULT: 超时 / 队列非空 / pause / 释放
    DETACHING_SYSCALL --> DONE_SYSCALL_DETACHED: 原 OwnerTID 写 LastOwnerTID 并清 OwnerTID
    DETACHING_FAULT --> DONE_FAULT_DETACHED: 原 OwnerTID 写 LastOwnerTID 并清 OwnerTID
    DONE_SYSCALL_DETACHED --> RUN_QUEUED: 下次入队
    DONE_FAULT_DETACHED --> RUN_QUEUED: 下次入队
```

| 核心不变量 | 契约 |
|---|---|
| 快速亲和返回（`RUN_AFFINE_RET`） | 如果上次退出是系统调用（syscall），且这次只需改返回值寄存器 `X0`（同时 `FlagFPDirty` 未置位、TLS 未变），Sentry 就只写入 `RetVal` 并发 `CAS(DONE_SYSCALL_AFFINE -> RUN_AFFINE_RET)`（原子比较并交换），跳过整套通用寄存器和 `FPState` 拷贝 |
| syscall 零信号开销 | 系统调用完成时只回写寄存器、TLS 与 `FPState`，不读写 `SignalInfo` / `SigError`，省去信号相关字段的开销 |
| 两步安全脱绑与 `draining` | 只要槽位进入任意 `DETACHING_*` 状态，就只能由原持有线程 `OwnerTID` 写入 `LastOwnerTID`、清空 `OwnerTID`，再 CAS 切到 `DONE_*_DETACHED` 才算脱绑完成。Sentry 要释放正处于亲和或脱绑中的槽位时，会先放入 `draining` 队列，等它真正变成 `DONE_*_DETACHED` 后才归还到空闲链表 `slotFree`，彻底消除 ABA 竞态（执行端 `ExecutionPermit` 移交与暂停排空见 [Hosted 执行](../execution/hosted.md)） |
| 跨线程 `FPState` 一致性 | 执行线程从队列认领槽位时，只要满足以下任意条件——原线程不是自己（`LastOwnerTID != self.id`）、上次跑的不是这个槽位（`last_cid != cid`）、`collect_epoch` 有变化，或 `FlagFPDirty` 已置位——就一定会从共享槽重新加载 `FPState`，避免浮点寄存器状态错乱 |
| Vyukov 无锁票号环 | `DispatchQueue.Ring[4096]` 初始化时会填好第一圈的期望票号；执行线程每次认领任务后，以 `Release` 内存序写回下一圈票号 `(index + 4096) | InvalidContextID`，防止绕圈时覆盖未读槽位 |
| ARMv8.3 `+rcpc` 唤醒与按需 `futex` | 单个执行端进程内最多允许 1 条空闲执行线程在 `DispatchQueue` 上短自旋等待新任务。其余线程入睡前会先用 `SeqCst` 递增 `SleepingThreads` 再重读 `Tail`，与 Sentry 更新 `Tail` 后用 `LDAR` 读取 `SleepingThreads` 配对组成 RCsc StoreLoad 内存屏障，防止漏唤醒；Sentry 只在活跃空闲线程不足时才调用 `futexWake` |

---

## 进程模型、池化与自适应轮询

| 维度 | 契约 |
|---|---|
| 线程创建与复用 | Sentry 通过单次 `IExecutor.createThread(threadId, interruptPipe)` RPC，就能让执行端顺带完成线程创建、`F_SETOWN_EX` 中断信号绑定与 seccomp 规则安装（线程编号 `0..maximum_threads-1`，上限 128） |
| 死亡观察 | 依靠 `AIBinder_linkToDeath` 与终止 pipe 共同监测执行端异常退出。一旦进程死亡，`markDead()` 会置位 `dead`、`MappingDeadBit` 并将所有活跃槽位标记为 `DoorbellUnexpectedDeath`，立刻唤醒全部等待者；共享内存页等到[对应 Employee Binder 确认死亡](../process/lifecycle.md#最终退役)后再回收 |
| 进程名同步 | 通过 gVisor `ProcessNameObserver` 监听改名事件，再经 [`oneway IExecutor.setProcessName`](../ipc/executor-channel.md#setprocessname) 异步把代表线程组（ThreadGroup）的名称同步给执行端；地址空间空闲时显示为 `swapper` |
| 进程优先级正向降权 | 通过 `ProcessPriorityObserver` 与 `oneway IExecutor.setProcessPriority(nice)` 把容器内的低优先级策略同步为执行线程的正向降权（只降不升）：`SCHED_IDLE -> 19`，`SCHED_BATCH -> clamp(max(n, 5), 0, 19)`，`SCHED_OTHER` 只透传 `1..=19`（`n <= 0` 一律钳位为 `0`）。同地址空间有多个活跃线程组时取最小降权偏移，宿主线程最终 nice 值为 `min(19, baseNice + demotionNice)`，归还空闲池时重置回 `baseNice` |
| 自旋预算与协询等待 | 客体执行线程的基准 nice 值与 Sentry 同级。为防止大核被自旋打满，Sentry 全局并发自旋预算限制为 `spinBudget = 1`（`!disableFastPath`），由 `adaptive_spin.go` 按 2-竞争上限（`[base/4, 2*base]` 即 `5–40 µs`，仅可捕获等待 `<= ceiling` 抬高 EMA、长计算运行 `> ceiling` 向 0 衰减）动态收敛单次自旋上限；单个 `Context` 连续两次慢路径休眠后直接跳过自旋与协询集合进入 `FUTEX_WAIT`，直至再次观测到快返回才恢复自旋。热路径冲突时，超出预算的并发热 Task 携带不可变截止时间进入 `waiters.go` 的 64 位协询集合，由唯一自旋者用户态唤醒或按个体截止时间逐个驱逐（接力只延续原剩余预算）；准备休眠前，`PrepareSleep()` 会主动发起 `DETACHING_*` 释放绑定的亲和线程 |
| 空闲复用池 | `pool.go` 按历史并发峰值自适应保留一批空闲 `AddressSpace`，并执行两级淘汰与内存压力回收，详见[空闲 executor 复用池](../process/lifecycle.md#空闲-executor-复用池) |

### 单核配置

当可用 CPU 不超过 1 个（`min(runtime.NumCPU(), runtime.GOMAXPROCS(0)) <= 1`），或显式设置了 `opts.DisableFastPath` 时，`asl` 会永久关闭 Sentry 与执行端两侧的快速路径（`FastPathDisabled = 1`、`deep_sleep_ticks = 0`）。此时每次往返都走 `DONE_*_DETACHED` 并通过 `futex` 阻塞切换，避免单核上自旋白白抢占 CPU。因此，评估 syscall 和整程序性能必须基于多核配置；单核结果仅用于问题诊断，报告中必须明确注明。

---

## 规则

- 共享内存布局与状态机常量只定义在 `contracts/abi/go/hosted/wire.go` 一处，编译期由 `//tools/hosted-abi` 生成给 Rust 使用。
- 动态二进制翻译（DBT）代码缓存的一致性维护与整窗 `munmap` 清理都由执行端自行负责（见[缓存与代码一致性](../execution/cache-and-coherence.md)），不为此新增内核通知或专用重置 RPC。
- 附加的 seccomp 规则只安装在 `a64-exec-*` 执行线程上，详见[安全模型](../../architecture/security.md)。
