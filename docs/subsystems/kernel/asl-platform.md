# asl 执行平台

[文档目录](../../README.md) · [Hosted 执行](../execution/hosted.md) · [子页虚拟化](../execution/subpage-virtualization.md) · [Executor 通道](../ipc/executor-channel.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/platform/asl/` · `contracts/abi/go/hosted/` · `runtime/executor/rust/`

**`platform/asl`（`runtime/sentry/go/pkg/sentry/platform/asl`）是 Sentry 专为 Android Hosted Rust 执行端实现的原生 gVisor `platform.Platform`。** 它定义跨进程单一连续共享内存协议区（`contracts/abi/go/hosted/wire.go`，`ProtocolBytes = 0x814000`），通过亲和门铃状态机、无锁票号环与映射通道承接 guest 执行热路径；进程生命周期与 FD 控制由外围 `IExecutor` NDK Binder 与内核信号 pipe 承担（见 [Executor 通道](../ipc/executor-channel.md)），Rust 侧 `RunControl` 与线程许可管理见 [Hosted 执行](../execution/hosted.md)。

```mermaid
flowchart TB
    S["Sentry · platform/asl"]
    W["单一连续共享协议区（0x814000 · 16 KiB 对齐）：Mapping · DispatchQueue · ContextSlot[4096]"]
    E["executor Employee · runtime/executor/rust"]
    T["a64-exec-* 原生执行线程"]
    S <-->|"亲和门铃 · 无锁票号队列 · 双段映射通道"| W
    W <--> E
    S -->|"IExecutor NDK Binder：attach · createThread · filesUpdated · 名称与优先级"| E
    S -->|"非阻塞信号 pipe：SIGCHLD 中断 · SIGKILL 终止"| E
    E --> T
```

---

## 共享内存布局（`contracts/abi/go/hosted`）

协议结构体与常量唯一定义在 `contracts/abi/go/hosted/wire.go`，由 `//tools/hosted-abi` 在编译期生成 Rust 常量与字段偏移表注入 `shim`，双端零手写镜像。客体虚拟页恒为 `GuestPageSize = 4 KiB`，协议区按 `ProtocolAlign = 16 KiB` 分段，使 4 KiB 与 16 KiB 宿主页内核共用同一静态 ABI。

| 区间 | 偏移 | 大小 | 权限（Sentry / Executor） | 职责 |
|---|---|---|---|---|
| `MappingRequest` | `0x0000` | 16 KiB | RW / RO | 映射控制请求（`ReqSeq`、`Sysno`、`Args[6]`）；独立 16 KiB 只读段杜绝执行端篡改 |
| `MappingReply` | `0x4000` | 16 KiB | RW / RW | 映射控制回复（`AckSeq` 含 `MappingSentryWaiting`/`MappingDeadBit`、`Ret`） |
| `DispatchQueue` | `0x8000` | 36 KiB（步进至 `0x14000`） | RW / RW | 4 条独立 64 B 缓存行（`Tail`/`FastPathDisabled`、`Head`、`SleepingThreads`、`WakeSeq`）+ `Ring[4096]` 无锁票号环 |
| `ContextSlot[4096]` | `0x14000` | 8 MiB | RW / RW | 每 Context 2048 B（64 B 缓存行分组）：门铃与快返载荷、通用寄存器与 TLS、故障信号载荷、528 B `FPState` |

整个协议区总计 `ProtocolBytes = 0x814000` 字节，在 `MemoryFile` 中以 `Align: ProtocolAlign, Phase: 0` 分配，由 `IExecutor.attach` 在高位逻辑区间 `StubStart`（`1 << 47`）至 `StubEnd`（`StubStart + 0x814000`）一次性映射；后续新建执行线程直接复用该共享协议区，无需逐线程映射共享栈页。

- **4 KiB / 16 KiB 宿主页双兼容与 `ProtectIfMapped`**：`asl.New` 校验客体 `PageSize == 4 KiB` 且宿主页为 `4 KiB` 或 `16 KiB`。`AddressSpace` 实现 `platform.ProtectIfMappedAddressSpace`：纯降权经 `MappingChannel` 发送 `SYS_MPROTECT`（跳过空洞并保留逻辑 `PROT_EXEC`），降至 `PROT_NONE` 走 `Unmap`，提权与混合权限变更由 `mm.MProtect` 走 `MapFile`；完整三层 4 KiB / 16 KiB 虚拟化架构见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)。

---

## 亲和门铃状态机与脱绑协议

每个活跃 Context 占有一个 `ContextSlot`（`cid ∈ 0..4094`），通过 `Doorbell` 单字（高 1 位 `WaitBit` + 低 31 位 11 态状态机）与执行线程直交：

```mermaid
stateDiagram-v2
    [*] --> IDLE
    IDLE --> RUN_QUEUED: Sentry 写完整现场并入 DispatchQueue
    RUN_QUEUED --> DONE_SYSCALL_AFFINE: syscall 完成且允许亲和自旋
    RUN_QUEUED --> DONE_SYSCALL_DETACHED: 快速路径关闭 / 队非空 / 暂停中
    RUN_QUEUED --> DONE_FAULT_AFFINE: 故障完成且允许亲和自旋
    RUN_QUEUED --> DONE_FAULT_DETACHED: 快速路径关闭 / 队非空 / 暂停中
    DONE_SYSCALL_AFFINE --> RUN_AFFINE_RET: 仅改 X0，CAS 直交（热路径）
    DONE_SYSCALL_AFFINE --> RUN_AFFINE_FULL: 改完整现场，CAS 直交
    DONE_FAULT_AFFINE --> RUN_AFFINE_FULL: 改完整现场，CAS 直交
    DONE_SYSCALL_AFFINE --> DETACHING_SYSCALL: 超时 / 队非空 / pause / 释放
    DONE_FAULT_AFFINE --> DETACHING_FAULT: 超时 / 队非空 / pause / 释放
    DETACHING_SYSCALL --> DONE_SYSCALL_DETACHED: 原 OwnerTID 写 LastOwnerTID 并清 OwnerTID
    DETACHING_FAULT --> DONE_FAULT_DETACHED: 原 OwnerTID 写 LastOwnerTID 并清 OwnerTID
    DONE_SYSCALL_DETACHED --> RUN_QUEUED: 下次入队
    DONE_FAULT_DETACHED --> RUN_QUEUED: 下次入队
```

| 核心不变量 | 契约 |
|---|---|
| 快速亲和返回（`RUN_AFFINE_RET`） | 上次退出为 syscall 且仅 `X0` 变化、无 `FlagFPDirty` 且 TLS 未变时，Sentry 只写 `RetVal` 并发 `CAS(DONE_SYSCALL_AFFINE -> RUN_AFFINE_RET)`，跳过完整寄存器与 `FPState` 拷贝 |
| syscall 零信号开销 | syscall 完成仅回写寄存器、TLS 与 `FPState`，不读写 `SignalInfo` / `SigError` |
| 两步安全脱绑与 `draining` | 任何 `DETACHING_*` 状态只能由原 `OwnerTID` 写入 `LastOwnerTID`、清除 `OwnerTID` 并 CAS 至 `DONE_*_DETACHED`；Sentry 释放亲和/脱绑中的槽位先入 `draining` 队列，进入 `DONE_*_DETACHED` 后才归还 `slotFree`，消除 ABA 竞态（执行端 `ExecutionPermit` 移交与暂停排空见 [Hosted 执行](../execution/hosted.md)） |
| 跨线程 `FPState` 一致性 | 线程经队列认领槽位时，若 `LastOwnerTID != self.id`、`last_cid != cid`、`collect_epoch` 变更或置位 `FlagFPDirty`，必然从共享槽重载 `FPState` |
| Vyukov 无锁票号环 | `DispatchQueue.Ring[4096]` 初始化为首圈期望票号，执行端认领后以 `Release` 写回下一圈票号 `(index + 4096) | InvalidContextID`，防跨圈覆盖 |
| ARMv8.3 `+rcpc` 唤醒与按需 `futex` | 进程内至多 1 条空闲执行线程在 `DispatchQueue` 短自旋；其余线程入睡前以 `SeqCst` 递增 `SleepingThreads` 再重读 `Tail`，与 Sentry 更新 `Tail` 后 `LDAR` 读 `SleepingThreads` 构成 RCsc StoreLoad 对；Sentry 仅在活跃空闲线程不足时 `futexWake` |

---

## 进程模型、池化与自适应轮询

| 维度 | 契约 |
|---|---|
| 线程创建与复用 | `IExecutor.createThread(threadId, interruptPipe)` 单次 RPC 完成线程创建、`F_SETOWN_EX` 信号绑定与 seccomp 安装（编号 `0..maximum_threads-1`，上限 128） |
| 死亡观察 | 由 `AIBinder_linkToDeath` 与终止 pipe 驱动：`markDead()` 置 `dead`、`MappingDeadBit` 与活跃槽 `DoorbellUnexpectedDeath` 并唤醒全部等待者；共享页在[对应 Employee Binder 死亡](../process/lifecycle.md#最终退役)后回收 |
| 进程名同步 | 经 gVisor `ProcessNameObserver` 与 [`oneway IExecutor.setProcessName`](../ipc/executor-channel.md#setprocessname) 异步同步代表 ThreadGroup 名称（空闲为 `swapper`） |
| 进程优先级正向降权 | 经 `ProcessPriorityObserver` 与 `oneway IExecutor.setProcessPriority(nice)` 异步同步正向降权：`SCHED_IDLE -> 19`、`SCHED_BATCH -> clamp(max(n, 5), 0, 19)`、`SCHED_OTHER` 仅透传 `1..=19`（`n <= 0` 钳位 `0`）；多活跃线程组取最小降权偏移，宿主目标 `min(19, baseNice + demotionNice)`，归池复位至 `baseNice` |
| 自旋预算与协询等待 | 客体执行线程基准 nice 与 Sentry 同级；`spinBudget = min(max(1, availCPUs/4), 2, nativeThreads)` 防大核被自旋打满。`adaptive_spin.go` 每 64 次采样动态估计 `timeout()`（20–80 µs，`spinWait` 上限 `2 * timeout()`）；超额并发 Task 进入 `waiters.go` 64 位协询集由自旋者用户态唤醒，`PrepareSleep()` 主动发起 `DETACHING_*` 释放亲和线程 |
| 空闲复用池 | `pool.go` 按并发峰值自适应保留空闲 `AddressSpace` 并执行两级淘汰与压力回收，详见[空闲 executor 复用池](../process/lifecycle.md#空闲-executor-复用池) |

### 单核配置

可用 CPU 至多一个时（`min(runtime.NumCPU(), runtime.GOMAXPROCS(0)) <= 1` 或显式设置 `opts.DisableFastPath`），`asl` 永久关闭 Sentry 与执行端两条快速路径（`FastPathDisabled = 1`、`deep_sleep_ticks = 0`），每次往返均经 `DONE_*_DETACHED` 与 futex 切换。syscall 与整程序性能结论必须基于多核配置，单核结果仅作诊断并注明。

---

## 规则

- 共享内存布局与状态机常量唯一定义在 `contracts/abi/go/hosted/wire.go`，经 `//tools/hosted-abi` 编译期生成给 Rust。
- DBT 代码缓存一致性与整窗 `munmap` 清理归执行端（见[缓存与代码一致性](../execution/cache-and-coherence.md)），不为此新增内核通知或专用重置 RPC。
- 附加 seccomp 仅安装于 `a64-exec-*` 执行线程，见[安全模型](../../architecture/security.md)。
