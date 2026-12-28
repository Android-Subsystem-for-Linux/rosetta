# asl 执行平台

[文档目录](../../README.md) · [Hosted 执行](../execution/hosted.md) · [Executor 通道与映射文件](../ipc/executor-channel.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/platform/asl/` · `contracts/abi/go/hosted/` · `runtime/executor/rust/`

**Sentry 使用的 `asl` 平台（`runtime/sentry/go/pkg/sentry/platform/asl`）是专为 Android Hosted 执行器（`runtime/executor/rust`）设计的原生 gVisor `platform.Platform` 实现。**

`asl` 与执行端通过单一连续共享内存协议区（`wire`）交换映射命令、Context 分派与亲和门铃状态，Android 进程生命周期与映射 FD 交付由外围 `IExecutor` NDK Binder 与内核信号 pipe 承接。

```mermaid
flowchart TB
    S["Sentry（platform/asl）"]
    W["单一连续共享协议区（0x814000，16 KiB 对齐）<br/>MappingRequest/Reply · DispatchQueue · ContextSlot[4096]"]
    E["executor Employee（runtime/executor/rust）"]
    T["a64-exec-* 原生执行线程"]
    S <-->|"亲和门铃 · 无锁票号队列 · 双页映射通道"| W
    W <--> E
    S -->|"IExecutor NDK Binder：attach / createThread / filesUpdated / setProcessName / setProcessPriority"| E
    S -->|"非阻塞信号 pipe：SIGCHLD 中断 / SIGKILL 终止"| E
    E --> T
```

## 共享内存布局（`contracts/abi/go/hosted`）

协议结构体与常量唯一定义在 `contracts/abi/go/hosted/wire.go`，由 `//tools/hosted-abi` 在编译期生成 Rust 常量与字段偏移表注入 `shim`，两侧零手写镜像结构。客体虚拟页恒为 `GuestPageSize = 4096`，协议区按 `ProtocolAlign = 16384` 分段，使 4 KiB 与 16 KiB 宿主页内核共用同一静态 ABI。

| 区间 | 偏移 | 大小 | 权限（Sentry / Executor） | 职责 |
|---|---|---|---|---|
| `MappingRequest` | `0x0000` | 16 KiB | RW / RO | 映射控制请求（`ReqSeq`、`Sysno`、`Args[6]`）；独立 16 KiB 只读段杜绝执行端篡改 |
| `MappingReply` | `0x4000` | 16 KiB | RW / RW | 映射控制回复（`AckSeq` 含 `MappingSentryWaiting`/`MappingDeadBit`、`Ret`） |
| `DispatchQueue` | `0x8000` | 36 KiB（步进至 `0x14000`） | RW / RW | 4 条独立 64 B 缓存行（`Tail`/`FastPathDisabled`、`Head`、`SleepingThreads`、`WakeSeq`）+ `Ring[4096]` 无锁票号环 |
| `ContextSlot[4096]` | `0x14000` | 8 MiB | RW / RW | 每 Context 2048 B（64 B 缓存行分组）：Line 0 门铃与快返载荷、Lines 1..5 通用寄存器与 TLS、Lines 6..8 故障信号载荷、Lines 9..17+ 528 B `FPState` |

整个协议区总计 `ProtocolBytes = 0x814000` 字节，在 `MemoryFile` 中以 `Align: ProtocolAlign, Phase: 0` 分配，由 `IExecutor.attach` 借用单份 `memoryFile` 在逻辑高位 `StubStart`（`1 << 47`）一次性映射到 `StubEnd`（`StubStart + 0x814000`）；后续新建线程直接复用该共享协议区，无需逐线程额外映射共享栈页。

### 4 KiB / 16 KiB 宿主页双兼容与 `ProtectIfMapped`

- **双轨页校验**：`asl.New` 校验客体 `hostarch.PageSize == hosted.GuestPageSize`（4 KiB）且宿主页 `hostarch.HostPageSize` 为 `4096` 或 `16384`。
- **双轨权限变更**：`AddressSpace` 实现 gVisor 可选接口 `platform.ProtectIfMappedAddressSpace`：对纯降权（`oldPerms.SupersetOf(newPerms)` 且 `newPerms.Any()`，如 `mprotect` `RW→R`/`RWX→RX` 及 `fork` CoW 降权）经 `MappingChannel` 发送 `SYS_MPROTECT`，跳过未映射空洞并在执行端保留逻辑 `PROT_EXEC`；降至 `PROT_NONE` 走 `Unmap`；提权及 `RW↔RX` 混合变更由 `mm.MProtect` 走 `mapASLocked`（`MapFile`），避免对只读 `MAP_PRIVATE` 映射调用 `SYS_mprotect` 破坏共享一致性。

## 亲和门铃状态机与脱绑协议

每个活跃 Context 持有一个 `ContextSlot`（`cid ∈ 0..4094`），通过 `Doorbell` 单字（高 1 位 `WaitBit` + 低 31 位 11 态状态机）与执行线程直交：

```mermaid
stateDiagram-v2
    [*] --> IDLE
    IDLE --> RUN_QUEUED: Sentry 写完整寄存器并入 DispatchQueue
    RUN_QUEUED --> DONE_SYSCALL_AFFINE: 执行线程完成 syscall 且允许亲和自旋
    RUN_QUEUED --> DONE_SYSCALL_DETACHED: 快速路径关闭 / 队非空 / 暂停中
    RUN_QUEUED --> DONE_FAULT_AFFINE: 执行线程触发故障且允许亲和自旋
    RUN_QUEUED --> DONE_FAULT_DETACHED: 快速路径关闭 / 队非空 / 暂停中
    DONE_SYSCALL_AFFINE --> RUN_AFFINE_RET: Sentry 仅改 X0，CAS 直交（热路径）
    DONE_SYSCALL_AFFINE --> RUN_AFFINE_FULL: Sentry 改完整现场，CAS 直交
    DONE_FAULT_AFFINE --> RUN_AFFINE_FULL: Sentry 改完整现场，CAS 直交
    DONE_SYSCALL_AFFINE --> DETACHING_SYSCALL: 超时 / 队非空 / pause / Sentry 释放
    DONE_FAULT_AFFINE --> DETACHING_FAULT: 超时 / 队非空 / pause / Sentry 释放
    DETACHING_SYSCALL --> DONE_SYSCALL_DETACHED: 原 OwnerTID 写 LastOwnerTID、清 OwnerTID 并 CAS
    DETACHING_FAULT --> DONE_FAULT_DETACHED: 原 OwnerTID 写 LastOwnerTID、清 OwnerTID 并 CAS
    DONE_SYSCALL_DETACHED --> RUN_QUEUED: 下次入队
    DONE_FAULT_DETACHED --> RUN_QUEUED: 下次入队
```

关键不变量：

- **快速亲和返回（`RUN_AFFINE_RET`）**：当上次退出为 syscall 且只有 `X0`（返回值）发生变化、无 `FlagFPDirty` 且 TLS 未变时，Sentry 只写 `RetVal` 并发 `CAS(DONE_SYSCALL_AFFINE -> RUN_AFFINE_RET)`，跳过完整寄存器与 `FPState` 拷贝。
- **syscall 零信号开销**：syscall 完成仅回写寄存器、TLS 与 `FPState`，不构造也不读写 `SignalInfo` / `SigError`。
- **两步安全脱绑与 `draining`**：任何 `DETACHING_*` 状态只能由原 `OwnerTID` 完成 `LastOwnerTID` 写入、`OwnerTID = InvalidThreadID` 清除与最终 `CAS(DETACHING_* [| WaitBit] -> DONE_*_DETACHED)`。Sentry 释放尚处于亲和/脱绑中的槽位时先挂入 `draining` 队列，待其进入 `DONE_*_DETACHED` 后才归还 `slotFree`，消除 ABA 与并发写竞态。
- **无全局锁 `RunControl` 与 `ExecutionPermit` 原位转移**：
  - `RunControl` 采用 256 个每线程 64 B 缓存行对齐的 `ReaderSlot`（辅以 `overflow` 计数与 `CacheAligned<AtomicU32>` `command`），消除多核读者竞争。
  - 执行线程进入 `DONE_*_AFFINE` 时，直接将已持有的 `Context` `ExecutionPermit` 原位转移给 `AffineSlot`；走 `RUN_AFFINE_RET`/`RUN_AFFINE_FULL` 唤醒时原位取回，仅未持有时回退调用 `RunControl::try_enter()`。
  - 映射编辑或 `full_guest_unmap` 调用 `RunControl::suspend()` 时，自旋线程观察到 `is_paused_or_stopping()` 立即执行两步脱绑并归还许可，保证暂停排空零竞态。
- **跨线程 `FPState` 一致性**：执行线程经队列认领槽位时，若 `LastOwnerTID != self.id`、`last_cid != cid`、发生过 `collect_epoch` 变更或置位 `FlagFPDirty`，必然从共享槽重载 `FPState`。
- **Vyukov 无锁票号环**：`DispatchQueue.Ring[4096]` 初始化为每槽首圈期望票号。执行端认领槽位后立即以 `Release` 写回下一圈票号 `(index + 4096) | InvalidContextID`，防止慢生产者或慢消费者跨圈覆盖。
- **ARMv8.3 `+rcpc` 唤醒安全与按需 `futex`**：进程内至多 1 条空闲执行线程在 `DispatchQueue` 短自旋（`queue_spinner`）。其余空闲线程入睡前以 `Ordering::SeqCst` 递增 `SleepingThreads` 再重读 `Tail`（强制 `LDAR`），与 Sentry 更新 `Tail` 后 `LDAR` 读 `SleepingThreads` 构成 RCsc StoreLoad 对。Sentry 仅在 `liveThreads - SleepingThreads <= 0` 或小于 `awakeContexts` 时调用 `futexWake`，避免无谓唤醒多余执行线程。

## 进程模型、池化与自适应轮询

| 维度 | 契约 |
|---|---|
| 线程创建与编号 | `IExecutor.createThread(threadId, interruptPipe)` 单次 RPC 完成线程创建、`F_SETOWN_EX` 信号绑定与 seccomp 安装；线程编号统一 `0..maximum_threads-1`（最大 128），直接复用共享协议区 |
| 死亡观察 | 由 `AIBinder_linkToDeath` 与终止 pipe 驱动：`markDead()` 置 `dead`、设 `MappingDeadBit`、置活跃槽 `DoorbellUnexpectedDeath`（Rust `DOORBELL_UNEXPECTED_DEATH`）并唤醒全部映射/门铃/队列等待者；共享页在[原 Employee Binder 死亡](../process/lifecycle.md#最终退役)后回收 |
| 进程名称同步 | 通过 gVisor 可选 `ProcessNameObserver` 与 `oneway IExecutor.setProcessName` 异步同步代表 ThreadGroup 名称（空闲为 `swapper`），不介入热路径 |
| 进程优先级正向降权 | 经 `ProcessPriorityObserver` 与 `oneway IExecutor.setProcessPriority(nice)` 异步同步客体正向降权，由 Android EAS/WALT 将后台容器调度至小核（规则见下） |
| 线程 nice 与自旋预算 | 客体执行线程基准 nice 与 Sentry 保持同级，避免 EAS 将前台客体压向小核；`spinBudget = min(max(1, availCPUs/4), 2, nativeThreads)` 防止大核被自旋打满 |
| 自适应轮询与协询等待 | `adaptive_spin.go` 动态调节轮询窗口，`waiters.go` 64 位位图协询集分担并发等待，`PrepareSleep()` 主动发起非阻塞 `DETACHING_*` 释放亲和线程（参数见下） |
| 空闲复用池 | `pool.go` 按并发峰值自适应保留空闲 `AddressSpace` 并执行两级空闲淘汰与内存压力回收，详见[空闲 executor 复用池](../process/lifecycle.md#空闲-executor-复用池) |

调度与自旋参数细节：

- **正向降权映射**：`SCHED_IDLE → 19`、`SCHED_BATCH → clamp(max(n, 5), 0, 19)`、`SCHED_OTHER` 仅透传 `1..=19`（`n <= 0` 钳位 `0`）。多活跃线程组取最小降权偏移，最终宿主目标为 `min(19, baseNice + demotionNice)`，归池复位至 `baseNice`。
- **自适应轮询与协询**：每 64 次采样动态估计 `timeout()`（基准 20 µs，范围 20–80 µs），`spinWait` 上限为 `2 * timeout()`（40–160 µs）。超出 `spinBudget` 的并发 Task 进入 `waiters.go` 协询集由自旋者用户态唤醒，离场或超时自动接力或回退 `futex`。

### 单核配置

可用 CPU 至多一个时（`min(runtime.NumCPU(), runtime.GOMAXPROCS(0)) <= 1` 或显式传入 `opts.DisableFastPath`），`asl` 永久关闭 Sentry 与执行端两条快速路径（`FastPathDisabled = 1`、`deep_sleep_ticks = 0`），每次往返都经 `DONE_*_DETACHED` 与 futex 切换。syscall 与整程序性能结论必须使用多核配置，单核结果只作诊断并注明。

## 规则

- 共享内存布局与状态机常量唯一定义在 `contracts/abi/go/hosted/wire.go`，经 `//tools/hosted-abi` 生成给 Rust。
- DBT 代码缓存一致性与整窗 `munmap` 清理归执行端；不为此新增内核通知或专用重置 RPC。
- 附加 seccomp 仅装在 `a64-exec-*` 执行线程上，见[安全模型](../../architecture/security.md)。
