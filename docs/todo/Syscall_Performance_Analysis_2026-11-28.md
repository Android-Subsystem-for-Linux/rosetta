# 系统调用性能分析与优化计划

**判断：系统调用有明确的优化空间，首先应研究完整往返中的交接、调度和执行端重入。** 历史 raw `getpid` 结果中，shim A64 为 **1.73 µs**，同机 A64 原生为 **0.128 µs**，约 **13.5 倍**。源码显示，即使 handler 只返回一个虚拟 PID，仍要完成 DBT 退场、共享现场发布、Sentry 接手处理、重新入队、现场恢复和执行许可检查。当前额外工作的位置已经清楚，各段时间及可消除比例仍需当前产物的真机测量。[历史结果][results]

优先级是：**补齐当前版本的分段基线；验证目标事件已经 ready 后的 `Goyield()`；研究执行端已编译入口的重复取锁与查找；再按实测贡献处理现场搬运和 I/O 后的全监视页检查。** 调整自旋阈值、直接绕过 Sentry 或只优化 `getpid`，都不适合作为第一步。前两者分别涉及 CPU 与等待延迟的交换、虚拟内核语义，后一种不符合通用执行框架的目标。

本报告同时记录一个源码可见的正确性问题：Sentry 写入后的监视页检查目前跟随执行线程的下一次取队列，检查可能早于原 Context 的实际写入完成。第 5 节给出时序和最小复现方案；这是缩小扫描范围或增加快速恢复入口之前需要解决的具体问题。

## 1. 范围与证据版本

本任务回应“为什么系统调用如此慢，还有没有优化空间”，交付供后续代理实施的完整调查报告。报告日期为 **2026-11-28**；本次完成源码复核与实验设计，没有修改运行时，也没有新增真机性能样本。

| 证据 | 固定版本或条件 | 在本文中的用途 |
|---|---|---|
| 当前主仓源码 | [`d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f`][source-commit] | 执行路径、具体操作、触发条件、工具能力 |
| gVisor 子模块 | [`6855ee5952f1098ec452462c327e41205307cd41`][gvisor-commit] | Sentry handler、调度、用户内存复制 |
| 历史 raw `getpid` | `79099d3f8e3a32738f491e1d7344e178506d4bb7`；设备 `951bc1ce0622`；`c0` 两颗 A78；release 独立 Hosted | 说明曾经测到的完整往返差距，不作为当前主仓或 APK 的实测成绩 |
| 性能研究规范 | [性能研究的归因与验收标准](../testing/performance.md) | 当前基线、同层对照、CPU 与墙钟分账、完整程序验收 |

本文使用四种证据：**历史实测**是已有结果；**源码事实**是可直接定位的操作和条件；**解释或候选**是根据这些事实提出的机制判断；**待测量项**列出改变判断所需的实验。操作次数、复制字节数和存在一把锁，都不等于耗时占比。

### 1.1 历史结果到底测了什么

同一份不经 libc 的静态程序分别编成 A64、x86_64；每轮连续执行 200,000 次 raw `getpid`，以批次时间除以调用次数。丢弃首轮，取后五轮中位数，各执行三次。以下数值来源于仓库保存的历史表，相关提交也记载了相同 Hosted 条件下的优化前后结果。[结果与条件][results] · [历史提交][historical-commit]

| 路径 | 历史每次平均成本 | 同层比较 |
|---|---:|---|
| A64 原生 | 0.128 µs | 原生参照 |
| shim A64 → Sentry | 1.73 µs | 原生的 13.52 倍，净多 1.602 µs |
| 原版 Box64 → 宿主内核 | 0.168 µs | A64 原生的 1.31 倍 |
| shim x64 → xta64 → Sentry | 2.13 µs | 原版 Box64 的 12.68 倍；比 shim A64 多 0.400 µs |

这些是**批平均的中位数**，不是逐次 syscall 的 p50，更没有给出 p95、p99。`0.400 µs` 是两条完整路径的净差，不能直接指定为某一个 bridge 函数的独占耗时。

同一历史提交的 CPU7 单核切换探针 `298 → 262 ns`，与双核 Hosted 的完整 syscall 往返属于不同层，不能从 `2.13 µs` 中扣除。结果页的公开 CPU 基准来自另一台 Kirin 980、另一版本 `d51f260`；libc `getpid` 的 `1.96 µs` 又是另一种输入。这些结果各自有效，不能拼成当前 syscall 的成本分解。[历史提交][historical-commit] · [结果页][results]

### 1.2 对普通程序意味着什么

短小、密集、串行的 syscall 最容易暴露这类固定往返：handler 本身做的工作少，交接和恢复占用的绝对时间仍然存在。计算程序则主要取决于翻译后代码质量；真实等待唤醒还要考虑另一线程何时运行；大块 I/O 会加入用户内存复制、文件系统与设备成本。三类负载要分别测量。

可用“调用次数 × 当前同负载每调用净增量”估计串行短调用的影响范围，但这一估计依赖工作量和阻塞行为。历史 `getpid` 的 13.5 倍延迟比不能当作所有软件慢 13.5 倍，也不能据此认定整个差距都是固定不可优化开销。

## 2. 一次普通 guest syscall 的实际路径

这里的 **Context** 是交给执行线程运行的 guest 现场，**ThreadContext（TC）** 是 Sentry 与执行端共享的现场结构，**Frame** 是 Rust 执行端的现场。Sentry 与 executor 是不同进程；executor 内部的执行线程和映射服务线程则属于同一执行端进程。[架构][architecture] · [Hosted 接入][hosted-doc]

```mermaid
sequenceDiagram
    participant G as Guest / DBT
    participant E as Rust 执行端
    participant D as Go systrap
    participant S as Sentry Task
    G->>E: SVC 翻译出口，保存 Frame
    E->>D: Frame 写入 TC，发布 syscall 事件
    alt 共享内存快路径
        D->>D: 观察状态，分派 ready，完成队列交接
    else 进入慢路径
        E-->>D: 条件性 futex 唤醒与等待恢复
    end
    D->>S: Switch 返回 syscall 事件
    S->>S: 执行 handler，写回返回值
    S->>D: 下一次 Switch，Context 重新入队
    D->>E: 认领 TC，载入 Frame
    E->>E: 执行许可、入口查找、原生现场恢复
    E->>G: 从 syscall 续点执行
```

### 2.1 A64 与 x64 的差别

A64 前端将 `SVC` 解码为 `ExitKind::Syscall`，续点为 `pc + 4`。执行端通过 `Stop::Boundary(ExitKind::Syscall)` 发布 `CONTEXT_STATE_SYSCALL_TRAP`。这条正常路径不依赖每次触发宿主 `SIGSYS`。[A64 译码][a64-front] · [运行循环][run] · [Context 发布][context]

x64 的 `SYSCALL` 还要离开 x64 执行进入 xta64，经 `EmuX64Syscall` 转为 A64 syscall，再通过 enter 返回 x64。Sentry 看到的是转换后的 **A64 syscall 号**；新增分类指标应同时记前端 ISA，避免把 A64 号解释为 x64 原号。[xta64 执行循环][xta64-doc]

### 2.2 ready 在哪一侧

Go `fastPathDispatcher` 等待的是 **executor 回交的 syscall/fault 事件**。`platformContext.Switch` 返回后，gVisor `runApp.execute` 才调用 `doSyscall`。handler 完成、返回值写回之后，下一次 `switchToApp` 才把 Context 再交给 executor。[Go 交接][subprocess] · [Task 执行循环][task-run] · [handler 分派][task-syscall]

因此，下文的“目标已 ready 后仍 yield”发生在 **Sentry 执行本次 handler 之前**。它不是“Sentry 已经完成 syscall，却迟迟不给执行端回复”。这一方向决定了打点位置和优化收益该记在哪一段。

### 2.3 另一条同名 syscall 服务

`syscallThread.syscall` 与 Rust `runtime/syscall.rs::Message::serve` 是辅助映射通道：Sentry 要求 executor 在自己的宿主地址空间执行 `mmap`、`mprotect`、`munmap`、`membarrier` 等操作。它通过双页消息和 futex 握手，服务线程位于 executor 中。[Go syscall 服务][syscall-thread] · [Rust syscall 服务][syscall-service] · [映射分派][mapping]

普通 `getpid` 走的是上图的 TC/队列路径，Sentry handler 返回虚拟线程组 ID。不能把辅助映射服务的 `syscallThreadMu` 或循环唤醒摊到每次 `getpid`。Binder、D-Bus 的出生、生命周期和映射交付也应与普通稳态 syscall 分开记账。[getpid handler][sys-thread] · [架构][architecture]

## 3. 当前完整往返包含哪些额外工作

下表是源码操作清单。**所有分段耗时、争用程度和端到端占比均未在当前产物上测量**；后续实验需要给各行补上实际发生次数、时间和覆盖范围。

| 阶段 | 当前确定的工作 | 发生条件 | 主要证据 |
|---|---|---|---|
| DBT 退场 | 保存 guest 现场，回到 Rust，形成 syscall 事件 | 普通 syscall 出口 | [前端][a64-front]、[运行循环][run]、[汇编入口][entry-asm] |
| TC 交回 | Frame→TC 800B 架构载荷，另写 siginfo 和协议字段 | 普通完成路径 | [payload][payload]、[Context][context] |
| 共享状态交接 | 活跃数、所有权、时间戳、Release 发布 State | 每次 Context 交回 | [Context][context] |
| Sentry 接手 | 轮询/扫描、`q.mu`、事件通知、末尾 `Goyield` | Sentry dispatcher 路径；睡眠按 fastpath 状态选择 | [dispatcher][shared-context]、[yield 实现][yield] |
| Sentry handler | flags 检查、固定数组查表、可选观测/拦截、handler、返回值处理 | syscall 类型及配置决定 | [分派][task-syscall]、[查表][syscalls] |
| 再入队及认领 | 共享 ring 原子操作，CID 所有权、AckedTime | 每次重新交付 Context | [Go 入队][subprocess]、[Rust 认领][receive] |
| 载入现场 | TC→Frame 800B 架构载荷 | 每次认领 | [payload][payload] |
| 已编译入口重入 | RunControl 读许可；AddressSpace、Code 两把 Mutex；映射和产物查询 | 普通已编译 A64 热命中仍经过 | [运行循环][run]、[许可][run-control]、[取码][source] |
| 原生执行会话 | 进程身份检查、原子读者登记、汇编恢复；退出后解除登记 | 每次原生执行入口/出口 | [原生会话][signal-run]、[原子协调][atomic-sync] |
| 用户数据复制 | 内部映射查找、读锁、实际数据复制或慢路补映射 | 需要 CopyIn/CopyOut 的 syscall | [Task 用户内存][task-usermem]、[MemoryManager][mm-io] |
| 监视页检查 | 复制全部 watched pages，逐页撤下或核验相关产物 | 特定可写用户缓冲的 syscall 后 | [写回检查][synchronization]、[一致性][coherence] |

### 3.1 800B × 2 是载荷，不是整个内存流量

`Context::load/store` 每个方向的架构载荷如下。[payload 实现][payload]

| 字段 | 字节数 |
|---|---:|
| 31 个通用寄存器 | 248 |
| SP、PC、PSTATE、TLS | 32 |
| FPSR、FPCR | 8 |
| 32 个 128 位 Q 寄存器 | 512 |
| **每方向合计** | **800** |

回写方向另有 `FPStateChanged=1`、128B `SignalInfo`、`Signo`、`SigError`，随后发布协议原子字段。外侧还有 Frame 与硬件寄存器之间的搬运、宿主现场保存恢复。实际生成指令、cache 状态和跨核所有权转移会影响时间，不能用 1.6KB 除以内存带宽得到这一段延迟。[Context][context] · [汇编入口][entry-asm]

Go 侧的 FP 恢复受 `needRestoreFPState` 控制；共享结构预留 3584B FP 区、按 4096B 分配，并不表示每次完整复制 4KiB。优化分析要统计实际分支和真实字节数。[Go FP 恢复][subprocess-unsafe]

### 3.2 重入的同步操作与查找

`RunControl::enter` 读取控制命令、取得执行读许可，再复查命令。随后 `State::entry` 按 AS→Code 顺序取得两把 Mutex，检查映射执行权限、查询已编译产物，再检查是否仍准入。AS/Code 锁在取入口后释放，RunControl 许可覆盖实际原生执行。[RunControl][run-control] · [State::entry][source]

这意味着短 syscall 恢复时确实重复承担取锁与查找。**“取了锁”与“等锁”必须分开记录**：串行无争用时，开销可能来自原子同步和目录查询；并发时才可能出现明显等待。需要分别测锁尝试次数、争用次数、持有时间、等待时间和并发增长曲线。

`Registration::execute` 还会准备原子进程状态；`AtomicSlot::reset_after_fork` 调用 `std::process::id()`，之后有 SeqCst 读者登记与退出协调。实际 Android 成品的 PID 查询是否进入内核，应以成品反汇编或宿主 syscall 计数确定。[原生会话][signal-run] · [原子协调][atomic-sync]

静默路径上的 `acknowledge_interrupt` 只检查原子字，有 pending 才读控制接收端；`Wake::notify` 服务暂停、停止等控制通知。静默 `getpid` 不应被计入固定一次控制 pipe read 或 Wake send。[控制接收][signal-control] · [Wake][signal-wake]

### 3.3 handler 查找与用户内存复制

当前 gVisor syscall 热查找已经是**定长数组索引**，不是每次查询 map；flags 也是按号读取。优先重写 syscall 表、猜测“全局表锁竞争”缺乏源码依据。[syscall 表][syscalls]

`getpid` handler 只返回虚拟线程组 ID，适合研究固定往返。`read/write`、结构体输出、路径参数等则通过 Task 与 MemoryManager 的 CopyIn/CopyOut 路径，涉及范围检查、内部映射、`activeMu.RLock` 和数据复制；缺映射时进入更重路径。需要按字节数、页数、iovec 数量和冷热状态单独研究。[getpid][sys-thread] · [用户内存][task-usermem] · [复制实现][mm-io]

## 4. Go 调度和等待策略：最先做同层 A/B 的候选

### 4.1 目标已经 ready，循环末尾仍 `Goyield`

`fastPathDispatcher.loop` 扫描发现目标 Context ready 后，会移出队列、设置 `done=true` 并通知。它继续处理本轮其他 Context，末尾仍无条件调用 `yield()`；下一轮才结算 `q.nr`、合并 entrants、交接 dispatcher 并退出。[dispatcher][shared-context]

正常 `!race` 构建的 `yield()` 调用 gVisor `sync.Goyield()`。其语义是把 Go processor 让给当前本地 runqueue 已有的其他 goroutine；它不是这里直接调用 `runtime.Gosched()`，也不意味着每次都产生宿主内核上下文切换。[yield 包装][yield] · [Goyield 定义][goyield]

**候选：目标事件已完成时，省去最后这次让出，立即进入既有收尾。** 保留同轮其他事件的通知、`nr` 结算、entrants 合并和下一 dispatcher 通知。不能在发现 `ctx == target` 时直接 return。还要注意 `done` 也可能由 SlowPath/Kicked 事件设置；实现时明确覆盖的事件类型，避免把这些路径误当已收到 syscall。[dispatcher][shared-context]

这项候选值得先测，因为修改位置集中、解释明确，也不需要先重做共享 ABI。验证重点为 ready→handler 入口的墙钟时间，同时覆盖串行短调用、高并发吞吐、公平性、阻塞调用和取消。收益与本地 runnable goroutine、CPU 配置有关，当前不预估收益百分比。

### 4.2 20 µs 不是每次 syscall 的固定等待

`deepSleepTimeoutNS=20000` 是基准阈值，handshake 基准为 500ns；初始化按计数器频率转换成 ticks。Sentry dispatcher 实际读取自适应的 `spin.timeout()`，执行端接收 `DeepSleepTicks`。[阈值和循环][shared-context] · [自适应策略][adaptive-spin]

当前循环只有处理到 Context 时才重置 `startedSpinning`。超时分支设置 `firstTimeout/slowPath`，**没有重新起算时间**。因此，“两个完整 20µs 窗口，所以每次至少 40µs”的解释不符合实现。事件提前到达会提前结束等待，宿主和 Go 调度也可能让实际恢复晚于阈值。

`waited` 包含 Sentry 入队到 executor 回交的区间，其中还有 guest 执行；`woke` 是慢路回交到 Sentry 恢复观察的延迟。它们分别都不是纯桥接成本和单次 `FUTEX_WAKE` 的内核耗时。[sharedContext 时间戳][shared-context] · [等待路径][subprocess] · [自适应策略][adaptive-spin]

策略实验需同时报告延迟、忙闲 CPU、快慢路径比例、futex 次数和 runnable 等待。缩短自旋可能省 CPU 却增加短调用延迟；延长自旋也可能挤压真正有工作要运行的线程。先看到实际分布，再选择策略。

### 4.3 单核会改变测到的机制

初始化在 `stubInitialized.Do` 中执行以下判断：[systrap 初始化][systrap]

```go
neverEnableFastPath = opts.DisableFastPath ||
    min(runtime.NumCPU(), gomaxprocs.Base()) == 1
```

因此需记录初始化的 `NumCPU`、`gomaxprocs.Base()`/GOMAXPROCS、各实际 TID affinity 和两侧 fastpath 状态。只记录外层命令用了 `taskset` 不够。单核结果用于诊断；主结论使用项目要求的多核配置。

## 5. I/O 后的监视页检查与完成顺序

### 5.1 当前实现检查全部监视页，没有 dirty bitmap

`writes_user_buffers` 当前仅枚举以下 A64 syscall 号：`read`、`readv`、`pread64`、`preadv`、`preadv2`、`recvfrom`、`recvmsg`、`recvmmsg`、`process_vm_readv`。x64 经 xta64 发出相同 A64 号。[检查条件][synchronization]

执行线程在交回这类 syscall 时设置局部 `sentry_wrote`，在**该线程下一次领取任意 Context 后**调用 `sentry_writes`。它复制 `BTreeSet` 中全部 watched pages，再逐页处理相关产物：先撤下索引窗口内与该页有依赖的产物，再对折叠数据读者核对实际字节。附近的折叠读者也可能在前一分支就被撤下，远距离读者则依赖字节比较。[运行循环][run] · [页集合][watch] · [一致性处理][coherence]

这项工作随监视页数、相关产物数及折叠读取量增长，可能放大 I/O 密集程序成本。它**不属于 `getpid` 的固定成本**。测量应固定 read 字节数和缓冲地址，仅改变监视页数量，同时计数扫描页数、比较字节数、撤下产物数及重新编译数。

枚举九种调用也不等于覆盖所有 Sentry 写用户内存的操作。若改为精确失效，应从实际 CopyOut/写入完成机制列出覆盖范围，而不是继续仅按 syscall 名猜测。

### 5.2 源码可见的时序问题

`sentry_wrote` 绑定执行线程，未绑定原 CID 的完成事件。因此，线程交回 Context A 的 read 后可以先执行 B，检查发生时 A 的 read 还未写入；A 完成后也可以由另一个执行线程接手。[运行循环][run]

完整 `State::entry` 并没有为这种情况每次核验字节：已准入产物只检查跳转表仍指向其原生入口，随即复用；`Code::validate` 在未准入路径才执行。`Code.revision` 用于冷编译发布，RunControl 保护执行端映射编辑和代码回收，这些都不是 Sentry 别名写入完成的自动通知。[取码和准入][source] · [Code 状态][code]

**判断：存在“提前检查、实际写入在后、旧产物继续准入”的源码路径，应先做最小设备复现。** 当前没有该场景的真机输出，不把它记为已复现的用户故障。

### 5.3 最小复现：写入被折叠的数据

使用折叠数据，使结果不受修改指令本身的缓存同步要求干扰。现有测试已有 `JMP [RIP+disp32]` 折叠形状，可复用测试制备与观测方法。[折叠逻辑][fold] · [现有读取测试][reads-test]

1. RX 代码页 K 含 x64 `JMP [RIP+disp32]`，引用独立 RW 页 SLOT。SLOT 初始指向返回 11 的 F1。两页距离须超过当前 `MAX_SOURCE_BYTES` 的索引扩展范围，确认 K 入口不在 `window(SLOT..SLOT+PAGE_SIZE)` 内，且其他 watched pages 不覆盖 K 的来源。
2. 预热 K，确认 SLOT 的值已被折叠、K 已准入。
3. Context A 发出 `read(fd, SLOT, 8)`；先保持 read 阻塞，不写 SLOT。
4. 同一执行线程领取 B，触发提前的 `sentry_writes`。K 不在 `admitted_overlapping` 查询窗口内，SLOT 未变，`admitted_readers` 的字节比较也通过，K 因而保留准入。只把代码页设成 RX、却让它靠近 SLOT，会被前一分支撤下，无法构成此复现。
5. B 执行一次 `getpid` 交回，让线程局部 `sentry_wrote` 变为 false。
6. Sentry 把 SLOT 写成返回 22 的 F2，完成 A 的 read，再恢复 A 调用 K。
7. 正确结果为 22；若得到 11，即暴露失效顺序问题。记录写入、扫描、恢复的先后，SLOT 字节、K 准入状态和是否进入 `validate`；若结果为 22，定位是哪次失效事件阻断了假设路径。

先用一个执行线程、两个 CID 控制时序，再扩展至两个执行线程和 CID 迁移。控制组在检查前完成写入，应返回 22。现有 `reads.rs` 测试覆盖写完后 `unadmit_written`，缺少上述先检查后写入的顺序。

### 5.4 优化契约

精确通知应与**实际写入及其完成发布**建立顺序，携带受影响范围，覆盖短写、错误前已写的前缀、多个 iovec、跨页、并发写者和 Context 迁移。检查工作再收敛为实际写入范围与监视页的交集。若引入 dirty epoch 或范围记录，那是新的设计候选，不能把它描述成现有机制。

这涉及跨 Go/Rust 的写入与失效契约，按仓库要求先评审方案，再实施；当前报告不改变这一契约。

## 6. 现有观测能力的精度与缺口

### 6.1 2048 ticks 的桶无法直接给出微秒级分段

`metrics.go` 有 80 个桶，桶宽为 2048 raw ticks。ARM64 `cputicks()` 读取 `CNTVCT_EL0`，频率来自 `CNTFRQ_EL0`，不是 CPU 核心主频。频率读取非正值时才回退 24MHz；该回退值不代表历史设备实测频率。[直方图][metrics] · [计数器读取][ticks-asm] · [频率换算][arm64-clock]

桶宽换算为 `2048 / CNTFRQ × 10^6 µs`：

| 假设 CNTFRQ，仅用于说明 | 每桶宽度 |
|---|---:|
| 19.2 MHz | 106.67 µs |
| 24 MHz | 85.33 µs |
| 1 GHz | 2.048 µs |

最后一桶合并所有 `≥ 79 × 2048 ticks` 的样本；`getMedian()` 返回桶尺度估计，最小非零值为 2048 ticks。当前两个方向的记录边界是 Sentry 入队→executor 认领，以及 executor 发布→Sentry task 恢复记录。它们既不覆盖完整 handler，也不等于 syscall 全往返。[metrics][metrics] · [时间戳边界][shared-context]

这组统计还参与快路控制，精细诊断应单独采样，避免只为提高图表精度就改变控制器政策。`systrap_profiling.go` 中若干带 `US` 名称的 debug 指标实际比较 2000、10000 等原始 ticks；默认无 `systrap_profiling` tag 时使用 fake builder。读取结果时必须按真实单位和实际构建 tag 解释。[debug 指标][profiling] · [默认实现][profiling-fake]

### 6.2 已有能力与仍需补齐的部分

| 能力 | 当前入口 | 解释边界 |
|---|---|---|
| syscall 事件追踪 | `runsc trace create/list/metadata/stream/delete` | 可选 syscall 点并离线统计；有事件序列化、传输开销和丢弃，需记录 drop 数 |
| 已注册 metrics 导出 | `runsc export-metrics` | 只能导出实际注册的指标，不自动得到按号成功调用分段 |
| `/task/syscalls` | gVisor Task 指标 | 是无 syscall 字段的总量，依赖 `sentry_profiling` tag |
| `/unimplemented_syscalls` | gVisor syscall 指标 | 有 sysno 字段，但只计未实现调用 |
| Go CPU profile | 设备 `hosted-probe -cpuprofile`；APK 的 `runsc profile cpu` | 覆盖 Go 侧，不覆盖 executor 全进程；公开 `device hosted` 当前不透传 `-cpuprofile` |
| systrap 延迟桶 | 现有 fastpath 控制统计 | 两段交接、粗粒度、未按 syscall 号拆分 |

依据：[trace 命令][trace-command]、[metrics 命令][metrics-command]、[Task 指标][task-metrics]、[syscall 指标][syscalls]、[Hosted probe][hosted-probe]、[device Hosted][hosted-tool]、[profile 命令][profile-command]。

实际缺口是：**低扰动的成功 syscall 按号计数、同一次调用的阶段关联、执行端与 Sentry 的共同时间线，以及无探针版本对照。** 现有 trace 可以帮助识别调用种类，但不应直接作为微秒稳态成本测量。构建工具也没有通用 profiling tag 透传入口，新增能力应进入既有构建与 device 体系。[构建工具][device-build]

## 7. 优化候选的顺序、实验与停止条件

优先级依据是证据清晰度、实现范围和对普通软件的潜在覆盖面，不是已经测出的收益排序。

| 顺序 | 候选或前置工作 | 最小能区分原因的实验 | 接受或停止条件 |
|---|---|---|---|
| P0 | 当前 release 完整往返与阶段计量 | 同源输入、匹配配置、无探针/有探针对照 | 原始样本、未知部分、扰动和操作次数齐全后，再选实现 |
| P0 | Sentry 写入完成顺序复现 | 第 5.3 节的两个 CID 与折叠数据 | 复现则先修契约；未复现则找出阻断时序的具体事件 |
| P1 | ready 后省去末尾一次 `Goyield` | 同一产物配置，仅改变目标完成后的让出 | ready→handler 缩短且吞吐、公平性、尾延迟无可靠回退 |
| P1 | 时间戳复用、按事件需要构造 SignalInfo | 先计时读取/构造次数，逐项 A/B | 保持计时边界、事件可见状态；收益小于波动则不保留复杂化 |
| P2 | 执行端已编译入口快速恢复 | 统计 AS/Code 取锁及查询成本，再研究当前准入入口命中 | 命中率和真实收益明确，所有失效/暂停/回收路径仍正确 |
| P2 | 写回后的精确范围失效 | 固定字节数，阶梯改变 watched pages | 工作量随实际受影响范围收敛，完成顺序和写入覆盖正确 |
| P3 | 减少 FP/SIMD 等现场重复搬运 | 统计修改集、CID 迁移、实际复制次数与贡献 | 完整可见现场仍正确，收益覆盖复杂度和维护成本 |
| P3 | 原生会话进程身份检查 | 成品反汇编、宿主 syscall 计数、局部 A/B | 明确其实际成本，出生/fork 生命周期仍正确 |
| 按结果选择 | 自旋、唤醒与 x64 bridge 的局部改进 | 分离短调用、阻塞通信和 x64 前端附加段 | 整程序延迟、CPU、资源一起改善；没有以忙等掩盖成本 |

### 7.1 时间戳和 SignalInfo 的边界

当前路径存在入队、ack、回交、等待和统计所需的多次计时；只有**同一语义时点的重复读取**才适合复用。`AckedTime` 与 `StateChangedTime` 表达不同事件，合并会破坏控制器和诊断含义。[Context 发布][context] · [认领][receive] · [Go 时间戳][shared-context]

syscall 完成当前会构造并写回 SignalInfo。延后或省去工作前，要列清 Go 对状态、Signo、SignalInfo 的读取及所有 fault、signal、seccomp 分支。优化目标是消除已经确认无人使用的重复工作，而不是让旧 siginfo 留在仍可能被读取的字段中。[Context 完成][context] · [Go 回交解析][subprocess]

### 7.2 快速恢复不等于保留一个旧原生指针

合理研究方向是：**先取得既有 RunControl 许可，再从当前 JumpTables 与 Arena owner 权威状态取得仍准入的产物；热命中省去重复 AS/Code 查询，未命中沿用现有完整入口。** 需要列清映射权限变化、源码修改、折叠数据改变、执行映像切换和代码区回收如何撤销这个入口。[入口与准入][source] · [Code][code]

尤其不能跨 syscall 保留旧 `Arc<Executable>`，只比较裸地址就继续执行。`Code::flush` 在排空后 rewind 并复用同一代码区地址，旧 Arc 延长映射寿命并不阻止该地址的机器码被覆盖。若确需缓存旧句柄，代码区代际必须在写许可内发布并使旧句柄失效；现有 `collect_epoch` 是恢复后的堆回收通知，不是可直接替用的代码有效性标识。[flush][code] · [暂停回收][synchronization] · [collect 使用][run]

RunControl 的暂停/停止顺序、真实 TC.Interrupt、所有权发布和信号完整现场是入口契约。该方向属于需要方案评审的架构调整，不能以“去掉两把锁”作为完整设计。[执行许可][run-control] · [暂停顺序][suspension] · [中断轮询][context-execute]

### 7.3 现场搬运与虚拟内核语义

FP/SIMD 是可研究的大块载荷，但 guest 跨 syscall 的寄存器保留、信号、sigreturn、调试读取、Context 迁移均依赖正确的完整现场。只在确认某段现场的权威位置和实际修改者之后，才引入条件式同步。[payload][payload] · [Go FP 恢复][subprocess-unsafe]

不为 benchmark 添加 `getpid` 专用入口，也不把 guest syscall 普遍透传为宿主 syscall。Sentry 的 PID、地址空间、FD、信号与权限语义需要保留；任何通用快速处理方案都必须先明确语义所有权和失效条件。当前首选仍是减少已有协议内的重复工作。

## 8. 下一轮测量方案

### 8.1 冻结输入与配置

每组记录主仓与子模块 SHA、各 ELF/APK SHA-256、编译器与构建命令、release/debug、独立 Hosted/APK、rootfs、Box64 版本与配置、缓存策略、设备与内核、CPU 型号、实际 CNTFRQ、CPU mask、nice、各关键 TID 的前后亲和性，以及 `NumCPU`、Base/GOMAXPROCS 和 fastpath 状态。strace、trace、seccomp 与 profiling tag 是否开启也要记录。

主对照为同源 A64 原生、shim A64、原版 Box64、shim x64。先做同设备双大核/多核的 release 独立 Hosted 归因，再给 APK 独立一组完整产品结果；运行入口不同的成绩不合并。冷启动和首轮单列，稳态至少三次交替顺序执行，保留全部轮次、失败和范围。[测量规范](../testing/performance.md)

### 8.2 工作负载矩阵

| 输入 | 可区分的成本 | 当前基础与需补内容 |
|---|---|---|
| raw getpid/gettid、身份查询、固定错误返回 | 固定往返与不同短 handler | 已有 getpid；其他性能输入需补 |
| futex WAIT 返回 EAGAIN、WAKE 无等待者 | 不含真实阻塞的 futex 处理 | 已有 EAGAIN；其他需补 |
| 两线程 futex、pipe/socketpair ping-pong | 调度、实际等待唤醒、快慢路 | 需补可校验、可控时序的专用性能输入 |
| read/write 多种长度、页数、iovec | 每调用固定项与每字节复制项 | 8B 同线程 pipe 已有，可扩展 |
| read/recv + watched pages 数量阶梯 | 全监视页检查与失效/重编译 | 需补计数与制备；getpid 作不扫描控制组 |
| mmap/mprotect/munmap，含代码页 | 映射服务、暂停、失效与重入 | 现有功能探针复用，计时负载另补 |
| fork/clone/exec | 出生、复用、生命周期成本 | a64bench 已有 fork 输入；需统一条件 |
| 多个并发 Context；大小核/双大核/正常多核 | 队列争用、跨核传递、吞吐与公平性 | 实际 TID 配置与 fastpath 状态核验 |
| 完整 syscall 密集普通程序 + 计算控制组 | 用户等待、资源和可靠性净收益 | 复用 cpubench 与真实 rootfs 软件；冷/热分开 |

`futex_eagain` 不测唤醒；同线程 8B pipe 写后读不测跨线程 ping-pong；每个 pipe 往返有两次 syscall。单核仅作为诊断列。[现有 payload][box64-payload]

### 8.3 建议的墙钟阶段

以下是**需要补的观测点设计**，不是现有 CLI 已能输出的指标。对同一调用，用 CID、调用序号、前端 ISA 和 A64 syscall 号关联，记录 executor TID 与 Sentry goroutine/线程关联；CID 可迁移，不能仅按线程配对。

| 点 | 语义边界 | 重点 |
|---|---|---|
| t0 | guest 发出 syscall 前 | 完整往返起点；与批次计时交叉核验 |
| t1 | executor 回到 Rust | DBT/汇编退场 |
| t2 | TC payload 完成并发布 State | 保存与发布成本 |
| t3 | Sentry 首次观察事件：快路 dispatcher/直接检查，慢路 futex 恢复后检查 | 发布到观察；记录实际观察路径 |
| t4 | task 恢复、进入 handler | 扫描、通知、yield 与 Go 调度 |
| t5 | handler 完成、返回值就绪 | 实际虚拟内核工作 |
| t6 | 下一次 Context 入队 | handler 后处理、再次交付 |
| t7 | executor 认领并完成载入 | 队列交接与 TC→Frame；二者可细分 |
| t8 | 取得许可与入口，准备原生执行 | 锁、目录查询、原生会话登记 |
| t9 | guest 从续点恢复 | 全往返终点 |

同一次调用的非重叠区间之和应覆盖 `t9 - t0`，未覆盖部分显式列出。异步工作可能与其他阶段并行，辅助线程 CPU 秒单独记账，不直接加到这条墙钟链上。若采用跨线程/跨进程计数器，要核对同一计时源、实际频率与跨核可比性。

实现以低采样率、线程本地缓冲和批量导出为起点，测量计时器读数与记录开销，比较无探针 release 与采样版本。先用已有事件和字段；新增跨语言字段必须按现有 ABI 单一来源定义。不要为每次 syscall 打文本日志。

除批平均外，另取逐次延迟的 p50/p95/p99/max、有效样本数、丢样数、超限次数与失败数。panic、executor death、Context stuck 作为可靠性失败保留；成功样本的尾分布明确只覆盖成功调用。CPU profile 解释执行时间，调度/等待观测解释不在 CPU 上的时间。

## 9. 可复用的现有工具

### 9.1 A64 短调用

`a64bench` 已有 `syscall-null [calls] [passes]`，执行 raw `svc #0` getpid，检查累计返回值，分配与输出位于计时外。默认五轮；匹配“首轮 + 后五轮”应明确传六轮。[a64bench 工具][a64bench-tool]

```sh
./gradlew device --args='a64bench -serial SERIAL -raw "syscall-null 200000 6"'
```

此命令只跑容器侧，没有自动原生配对；默认通过 `run-as` 制备 rootfs，需要已安装的 debug APK 与已构建的 runsc。release APK 需先按 [a64bench 说明][a64bench-readme] 制备 rootfs 并保留同一 ELF，再使用 `-staged`。`a64bench-compare` 面向十二个 DBT 核，不解析这项 syscall 输出。当前 `a64bench` 虽有公共 `-mask` 参数，其运行路径没有调用 `t.taskset`；不能仅添加 `-mask c0` 就把结果标成固定双核。[a64bench 实现][a64bench-tool]

Hosted 入口实际会应用 mask。下面是**调用者已经制备 rootfs 和 guest ELF 后**的模板，不是自动生成四路径输入的命令：[Hosted 工具][hosted-tool]

```sh
./gradlew device --args='hosted -serial SERIAL -mask c0 -rootfs ROOTFS -- /guest/program args'
```

### 9.2 四路径 syscall payload

`box64bench -mode syscall` 已有 raw getpid、futex EAGAIN 和 8B pipe 写/读；前两项每轮 200,000 次，pipe 每轮 10,000 次往返，带数据校验。[payload][box64-payload] · [device 工具][box64-tool]

```sh
./gradlew device --args='box64bench-build -box64-deb /path/to/box64_0.4.3-3+dfsg-1_arm64.deb'
./gradlew device --args='box64bench -serial SERIAL -unbound -passes 6 -repetitions 3 -mode syscall'
```

构建需要已有产品运行库、Zig 和符合工具要求校验值的 Debian 包；运行需要已安装的 debug 产品和 runsc。`-unbound` 实际是共同 `0xff` CPU 集，不是 `c0`；`-cpu N` 仅给单核诊断，没有正式的任意多核 mask 四路径选项。A64 为 musl 静态 ELF，x64 为 glibc ELF，也不是历史表那份双 ISA 静态 raw 程序。[box64bench 工具][box64-tool] · [构建工具][box64-build]

因此，下一轮应在现有 `tests/bench` 与 `tools/device` 内补统一 payload、release Hosted 四路径与明确多核配置。当前 tree 未找到历史 raw getpid 专用输入的完整可复现制备；先补输入及指纹，随后重测，不沿用历史数字。

### 9.3 契约回归与观测入口

已有设备契约测试可以复用：[shim 工具说明][shim-tools]

```sh
./gradlew device --args='shim -serial SERIAL -mask MASK -release -- runtime::tests::hosted::'
./gradlew device --args='queue -serial SERIAL -mask MASK'
./gradlew device --args='syscall -serial SERIAL -mask MASK'
```

最后一项验证的是双页映射 syscall 服务，不是 guest getpid 性能。`runsc trace`、`export-metrics`、`profile cpu` 用于现有观测；没有名为 `-syscall-stats` 或 `-profile-syscall` 的已落地统一入口。设备测试串行执行，正在跑容器或 baseline 时不安装 APK。

## 10. 后续任务与验收

### 10.1 执行顺序

- [x] 核对历史数据的设备、版本、构建模式、输入与统计边界。
- [x] 复核普通 syscall、辅助映射服务和控制通知的不同路径。
- [x] 定位 dispatcher yield、执行端重入、TC 载荷和监视页检查的实际条件。
- [x] 核对计数器单位、现有 metrics/trace 能力与工具参数限制。
- [ ] 在现有 bench/device 体系补齐共同输入、四路径、多核 release 入口及产物指纹。
- [ ] 取得当前无探针完整基线，并测量观测扰动与分段覆盖。
- [ ] 执行 Sentry 写入完成顺序的最小复现，确定具体失效契约。
- [ ] 先做 ready 后 yield 的独立 A/B，完整保留队列收尾和公平性验证。
- [ ] 根据当前分段贡献选择下一项，不同时叠加多个未经归因的优化。
- [ ] 对入口/写回/现场的架构调整提交具体设计评审，再实施。
- [ ] 完成普通程序、资源与正确性验收，将当前结果同步到对应结果页。

### 10.2 完成标准

**归因完成：** 当前总成本、工作量、各已覆盖阶段和未知部分齐全；CPU 与墙钟分开；探针扰动可见；至少一个同层对照能区分主要解释。没有找到优化方案的部分继续标为未归因或未解决，不宣称理论下界。

**候选成立：** 同输入、同环境、交替顺序下收益超过重复波动；返回值、errno、调用次数、校验值和失败记录完整。若差异落在波动范围内，记为未确定；若完整普通程序出现可靠回退，不接受为默认实现。尾延迟、空闲/忙碌 CPU、唤醒次数与 PSS/资源持有一并报告。

**正确性完成：** 按改动范围复用 hosted、queue、interrupt、native 等现有测试；入口变化覆盖映射替换、代码区回收与地址复用、信号完整现场、跨 Context 调度；写回变化覆盖第 5 节复现。实际优化落地后运行固定 release 的 ARM64 全 baseline 并与历史通过集合逐项比较，x64 使用对应 Box64 成品的官方测试集，具体门槛遵循 [AGENTS.md](../../AGENTS.md) 和 [验收说明](../testing/validation.md)。

**工程交付完成：** `./gradlew qualityCheck --warning-mode fail` 通过，行为和接口文档同步；完整普通程序的端到端时间、可靠性、资源占用与维护成本支持该修改。原始样本、A/B、指纹放在被忽略的 `tests/build/reports/` 等既定目录，正式结果页不依赖临时路径。

本次报告尚未执行真机分段、候选 A/B 或写回时序复现；现有可执行入口见第 9 节，需要新增的观测和统一输入见第 8～9 节。

## 源码与证据索引

下列代码链接固定到第 1 节版本，后续实现时先对照分支变化；规范性文档的相对链接指向仓库现行说明。

[source-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f
[gvisor-commit]: https://github.com/Android-Subsystem-for-Linux/gvisor/commit/6855ee5952f1098ec452462c327e41205307cd41
[historical-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/79099d3f8e3a32738f491e1d7344e178506d4bb7
[results]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/docs/results/shim.md
[architecture]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/docs/architecture/overview.md
[hosted-doc]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/docs/shim/hosted.md
[xta64-doc]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/docs/x64/xta64.md
[a64-front]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/frontend/a64.rs
[run]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/hosted/state/run.rs
[context]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/queue/context.rs
[payload]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/queue/context/payload.rs
[receive]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/queue/receive.rs
[entry-asm]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/asm/entry.S
[run-control]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/run_control.rs
[suspension]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/run_control/suspension.rs
[source]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/hosted/state/source.rs
[code]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/hosted/code.rs
[signal-run]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/signal/run.rs
[atomic-sync]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/atomic_sync.rs
[signal-control]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/signal/control.rs
[signal-wake]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/signal/wake.rs
[context-execute]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/queue/context/execute.rs
[synchronization]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/hosted/state/synchronization.rs
[watch]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/memory/address_space/watch.rs
[coherence]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/hosted/code/coherence.rs
[fold]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/hosted/state/source/fold.rs
[reads-test]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/hosted/code/tests/reads.rs
[shared-context]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/shared_context.go
[subprocess]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/subprocess.go
[subprocess-unsafe]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/subprocess_unsafe.go
[systrap]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/systrap.go
[yield]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/shared_context_norace.go
[adaptive-spin]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/adaptive_spin.go
[metrics]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/metrics.go
[ticks-asm]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/lib_arm64.s
[arm64-clock]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/systrap_arm64.go
[profiling]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/systrap_profiling.go
[profiling-fake]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/systrap_profiling_fake.go
[syscall-thread]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/pkg/sentry/platform/systrap/syscall_thread.go
[syscall-service]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/syscall.rs
[mapping]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/src/runtime/hosted/state/mapping.rs
[task-run]: https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/kernel/task_run.go
[task-syscall]: https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/kernel/task_syscall.go
[syscalls]: https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/kernel/syscalls.go
[sys-thread]: https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/syscalls/linux/sys_thread.go
[task-usermem]: https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/kernel/task_usermem.go
[mm-io]: https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/mm/io.go
[goyield]: https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sync/runtime_unsafe.go
[task-metrics]: https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/kernel/task.go
[trace-command]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/cmd/runsc/command_trace.go
[metrics-command]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/cmd/runsc/command_metrics.go
[profile-command]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/core/cmd/runsc/command_profile.go
[hosted-probe]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/tools/hosted-tests/cmd/main.go
[hosted-tool]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/tools/device/hosted.go
[device-build]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/tools/device/build.go
[a64bench-tool]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/tools/device/a64bench.go
[a64bench-readme]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/tests/bench/a64bench/README.md
[box64-payload]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/tests/bench/box64bench/bench.c
[box64-tool]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/tools/device/box64bench.go
[box64-build]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/tools/device/box64bench.go
[shim-tools]: https://github.com/Android-Subsystem-for-Linux/rosetta/blob/d8e1ec8a6c33bb27e869fd4b3cadc7ab5771f56f/shim/tools/README.md
