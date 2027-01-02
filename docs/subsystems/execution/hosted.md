# shim 的 Hosted 执行

[文档目录](../../README.md) · [shim 概览](overview.md) · [双宿主页虚拟化](subpage-virtualization.md) · [缓存与代码一致性](cache-and-coherence.md) · [asl 执行平台](../kernel/asl-platform.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/runtime/` · `contracts/abi/go/hosted/` · `contracts/aidl/executor/` · `tests/hosted/`

Hosted 是 `shim` 在 `executor` 进程里对接 `platform/asl` 的运行模式。整体协作分两步：Sentry（用 Go 编写的容器内核）先通过 NDK Binder 完成进程引导，再通过一块连续的共享协议内存区，把待运行的 guest A64 Context 交给 `executor` 进程中由 Rust 侧托管的原生执行线程。执行线程负责取码、编译或复用产物、在产物间原生跳转，遇到系统调用、内存故障或中断时再通过亲和门铃交回 Sentry。本页介绍 Executor 内部的对象所有权、线程生命周期、无锁暂停许可、映射编辑与安全关闭；共享协议区字节布局（`ProtocolBytes = 0x814000`）与门铃状态机见 [asl 执行平台](../kernel/asl-platform.md)，16 KiB 子页内存与别名池见[双宿主页虚拟化](subpage-virtualization.md#layer-2-executor-子页内存与别名池)。

## 所有权与生命周期

### 跨语言接入与控制面

Executor 的进程壳在 Kotlin（`ExecutorService`），核心执行引擎用 Rust 编写，而控制它的 Sentry 用 Go 编写。三者通过 UniFFI 与 C++ NDK Binder 打通控制面，全程零手工 JNI：

```mermaid
flowchart LR
    K["ExecutorService（Kotlin）"] -->|"UniFFI: create_executor_binder"| U["shim（Rust）"]
    U -->|"cxx::bridge 构造"| C["BnExecutor（C++ NDK Binder · IExecutor.aidl）"]
    C -->|"+1 AIBinder*"| K
    K -->|"JNA libbinder_ndk.so toJavaBinder"| IB["IBinder 返回 Sentry"]
    S["Sentry（Go + cgo BpExecutor）"] -->|"IExecutor NDK Binder"| C
    C -->|"cxx 转发"| ES["EndpointState（Rust）"]
    ES --> EX["Executor（Rust 生命周期）"]
    S -->|"非阻塞信号 pipe"| EX
    S <-->|"asl 共享协议区"| EX
```

- **UniFFI 入口**：`shim` 只向 `ExecutorService` 导出一个函数 `create_executor_binder(max_threads, trusted_uid, cache_dir) -> u64`，返回带 `+1` 引用计数的 `AIBinder*` 指针值，Kotlin 再经 JNA 转成 `IBinder` 交回 Sentry。
- **NDK Binder 桥接**：`IExecutor` 由唯一定义的 `.aidl` 文件（`aidl --lang=ndk --min_sdk_version=29`）生成 C++ 绑定，通过 `cxx` 转发给 Rust 侧的 `EndpointState`；Go 侧与 Rust 侧都不导出手工 JNI 函数。
- **Rust 内部控制接口**：`Executor` 只向 Rust 内部调用方（`EndpointState`、`hosted_peer` 与测试）公开 `open`、`ready`、`create_thread`、`files_updated`、`set_process_name`、`set_process_priority` 与 `close`，其中 `close` 与 `Drop` 共用同一套停止和线程 join 逻辑。

### 进程内对象所有权

为了确保进程关闭时所有后台线程都能被干净 join、不会因循环引用泄漏，`Executor` 统一持有对外生命周期与线程句柄，而工作线程只持共享的 `Arc<State>`，绝不反向持有 `Executor`：

```mermaid
flowchart TB
    E["Executor：对外生命周期"] --> J["线程句柄与内部 Wake 表"]
    E --> C["kill 接收端"]
    E --> S["Arc 共享 State"]
    J --> S
    S --> A["AddressSpace 与文件资源表"]
    S --> M["ProtocolRegion（映射通道 · 分派队列 · ContextSlot）"]
    S --> R["RunControl（本地命令与执行许可）"]
    S --> B["Code（产物目录与 64 MiB Arena）"]
    B --> X["entries（Executable 强所有权）"]
    B --> N["JumpTables（每 ISA 非拥有两级入口表）"]
```

`Executor` 持有原生线程 join 句柄、Wake 强引用与 `a64-syscall` 服务线程；各工作线程仅持有 `Arc<State>`。

| 对象 | 发布、生命周期与失败语义 |
|---|---|
| Attach 输入与输出 | 接收 `memoryFile` 与 `kill` pipe 两个 FD（见 [Executor 通道与映射文件](../ipc/executor-channel.md)）；参数非法或配置失败时释放已接管副本。成功后打开 `/proc/self/fd` 与 `/proc/self/limits`，通过 `ExecutorAttachResult` 一次性移交给 Sentry 并立刻关闭本地副本。单个进程只允许一次成功 Attach |
| Bootstrap 与协议区 | 引导消息由 `contracts/proto/` 生成；静态协议区布局（`ProtocolAlign = 16 KiB`、`ProtocolBytes = 0x814000`，详见 [asl 执行平台](../kernel/asl-platform.md)）由 `tools/hosted-abi` 从 `contracts/abi/go/hosted` 编译期生成到 `crate::abi`。初始化构造阶段检查 `protocol_file_offset` 与 `minimum_capacity` 的 16 KiB 对齐、`maximum_threads` 及基准优先级 `base_nice = min(thread_priority, 19)`；`Attach` 在 `StubStart..StubEnd` 一次性固定整段 `ProtocolRegion`，启动 `a64-syscall` 线程后回报 PID/TID 与容量 |
| 地址空间 | 支持 4 KiB 与 16 KiB 宿主页内核（拒绝其他宿主页尺寸），客体逻辑页恒为 4 KiB。首次承诺容量为零时申请 312 GiB 连续 VA，已有承诺时按精确值申请（上限受[跳转表](cache-and-coherence.md#原生分派跳转表与发布同步) 512 GiB 约束）；当 `capacity >= 1 GiB` 时，窗口两端各加 4 GiB `PROT_NONE` 保护带（共保留 320 GiB）。16 KiB 宿主还会额外启用平坦 PTE 表、`AliasPool` 与 4 态调和机，见[Layer 2: Executor 子页内存与别名池](subpage-virtualization.md#layer-2-executor-子页内存与别名池) |
| 执行线程创建 | `createThread(threadId, interruptFd)` 创建 pthread（要求 `threadId < maximum_threads`），按顺序完成异步信号屏蔽、独立信号栈登记、中断 pipe `F_SETOWN_EX` 绑定、Wake 登记、在 `threads` 锁下继承 `current_nice` 以及安装 [seccomp](../../architecture/security.md)，最后返回 TID 并进入消费循环 |
| 优先级正向降权 | `set_process_priority(nice)` 只接受 `[base_nice, 19]` 范围内的正向降权（即调低优先级），持 `threads` 锁更新 `current_nice` 并对所有存活的 `a64-exec-*` 线程调用 `setpriority(PRIO_PROCESS, tid, nice)`；线程已退出返回 `ESRCH` 时忽略，遇到 `EPERM`/`EACCES` 记告警而不终止进程 |
| 执行现场与故障隔离 | `Frame` 属于执行线程，Context 令牌只是临时借用它。亲和快返（`DOORBELL_RUN_AFFINE_RET`）只更新 `X0`，其他路径按 `LastOwnerTID`、`FlagFPDirty` 与 `collect_epoch` 判断是否需要重载 `FPState`。多指令 x86/x64 块译码或编译若遇到 `TranslateError::Unsupported`，会退化为入口单指令线性块（`persistent = false`）：入口指令本身未实现时返回 `Stop::Boundary(ExitKind::UnsupportedInstruction)` 交回调用方（`SIGILL` / `STATUS_ILLEGAL_INSTRUCTION`），未走到的冷分支不会波及合法前缀，也不终止 Executor 进程；仅当 `executor` 基础设施自身发生不可恢复故障时才真实终止进程，让 Sentry 立刻确认死亡，绝不留下假活 TID |

## 原生控制通知

来自 Sentry 的中断通知（执行线程自行绑定的中断 pipe，见 [Executor 通道与映射文件](../ipc/executor-channel.md)）和来自进程内部的暂停/停止通知（Hosted 内部 socketpair `Wake`）随时可能打断正在运行的线程。为了既不丢信号又不破坏中间状态，两类通知都会先置位**粘滞待处理标记**，一直保留到 Rust 侧明确确认：

| 通知到达位置 | 处理方式 |
|---|---|
| PC 落在生成码内 | 执行端没有共享原生分派例程；信号处理器按代码区登记表查到当前产物，再依据恢复点精确离场 |
| PC 落在 Rust 或离场汇编内 | 信号处理器只置位待处理标记，留给下一次入场门检查；回到 Rust 后统一确认通知并核对 `RunControl` 与 `ContextSlot.Interrupt` |

## 暂停、入场与关闭

当 Sentry 要修改 guest 内存映射时，必须保证不会和正在全速跑原生代码的执行线程撞车；但如果在每次进出原生代码时都抢一把全局锁，多核争用又会把吞吐拖垮。为此，`RunControl` 用一个本地原子命令字（标记停止或暂停）配合按 64 B 缓存行隔离的每线程读者槽位（256 槽 + 溢出计数），并使用 `SeqCst` 消除多核争用、堵住 ARMv8.3 `+rcpc` 乱序窗口。线程拿到的“执行许可”覆盖取码、编译和整条原生执行链，而 `AddressSpace`（AS）锁只在改映射或读快照时持有。

修改内存映射时，系统会在 AS 锁下先判断是否影响已有代码或共享别名槽，借此把操作分为“无需暂停”和“必须暂停”两类：
- **无需暂停**：编译产物只取自 guest `EXEC` 页，而宿主页本身从不带 `EXEC` 权限。因此在 4 KiB 宿主页内核上，仅仅授予 `EXEC` 权限或只修改数据页的编辑，可以直接让内核原子切换映射，不需要暂停执行线程（`fork` 后重建地址空间大多走这条无暂停路径）。
- **必须暂停**：凡是改变已有 `EXEC` 页、越出投影范围、首次启用 `/dev/xta64`、执行整窗 `munmap`，或者在 16 KiB 宿主上触发 [`edit_requires_pre_suspend`](subpage-virtualization.md#layer-2-executor-子页内存与别名池) 的编辑，都必须先调用 `RunControl::suspend()` 暂停并等全部执行线程安全退出来。因为内核在 `mprotect`/`munmap` 返回前已经冲掉了旧 TLB，如果只撤掉跳转表入口而不暂停线程，停留在旧产物循环里的线程还会继续跑旧代码直到循环出口。

| 编辑类型 | 处理 |
|---|---|
| 改变已有代码 / `edit_requires_pre_suspend` | 暂停全部执行线程 → 提交映射（16 KiB 宿主同步调和宿主页） → 撤下相交产物的原生准入 → 释放已撤销产物 → 恢复执行 |
| `ProtectIfMapped` 交集收窄 | `AddressSpace::protect` 按区间簿已有权限做交集收窄（`effective = entry.protection & prot`），绝不新增原区间缺失的权限位（兼容 gVisor 懒提权后再降权/CoW）：遇到 `Ledger` 空洞或已足够严格的段静默跳过，无交集段（`effective == 0`）解除映射回归 `PROT_NONE` 预留，拒绝 `prot == 0`（`EINVAL`），并保留 `Ledger` 里的逻辑 `PROT_EXEC`；真正提权由 Sentry 缺页或 `MapFile` 路径完成 |
| 首次映射 `/dev/xta64` 或纯 A64 `needs_atomic_sync` | 按需启用 `atomic_sync`：先通过 `RunControl::suspend()` 排空此前跳过原子同步入口的线程，再提交映射或发布需要串行化的 A64 Soft-MMU 原子产物 |
| 整窗 `munmap`（空闲归池） | 暂停线程，回收 L1 Arena 物理页与全部跳转表叶（见[L1 Arena 与回收](cache-and-coherence.md#取码l1-arena-与-l2-持久缓存)）；在 16 KiB 宿主上清零平坦 PTE 物理页并重置 `AliasPool`；清空 `x64_features`/`rewritten`/`execution_isa`/`native_code_bitmap`/`deopt_pcs`/`tso_unaligned_pcs`，并触发 `purge_thread_heap` 与 `request_collect()` |
| 只授予 `EXEC`（非预暂停） | 持 AS 锁直接提交，撤下相交产物的原生准入并推进 `revision`，让新变可读的缺边重新校验 |
| 只改数据页（非预暂停） | 持 AS 锁直接提交 |
| 任一编辑导致映射不可用 | 先置为不可撤销的停止状态并通知全部执行线程 |

每次映射编辑成功后，Hosted 会同步最新的 `execution_isa` 与 `native_code_bitmap`，并把仍然可写可执行的 x86/x64 监视页重新去掉写权限，见[x86 与 x64 自修改代码](cache-and-coherence.md#x86-与-x64-自修改代码)。

```mermaid
sequenceDiagram
    participant S as syscall 服务
    participant R as RunControl
    participant T as 执行线程
    participant A as AddressSpace 与 Code
    S->>R: 发布 PAUSE
    S->>T: 通知 Wake
    T->>T: 精确恢复 Frame 与 PC
    T->>R: 归还执行许可
    S->>R: 取得写许可
    S->>A: 编辑映射（含已提交的失败前缀）
    S->>A: 撤下相交原生准入并释放已撤销产物
    S->>R: 清除 PAUSE 并唤醒等待者
    T->>R: 重新取得许可并按恢复 PC 继续
```

暂停等待直接挂在命令字的 futex 上，没有定时轮询。无论编辑完全成功还是中途部分失败，只要涉及代码改变或授予 `EXEC`，就会撤下相交产物的准入；产物仍保留在目录里，下次入场时按真实字节和权限重新检查，没变的直接重新准入。

### 入场顺序、许可移交与关闭

每次从 Rust 侧切入原生代码，都严格按四步顺序执行：**确认旧通知 → 检查暂停/停止 → 读取并清除 `ContextSlot.Interrupt` → 跳入原生入口**：

- **亲和许可原位移交**：亲和自旋与 `DOORBELL_RUN_AFFINE_RET` 续跑直接把已持有的 `ExecutionPermit` 原位移交下去，省掉重复加解锁读者槽；但在进入 `flush_code`、`flush_pending_ic`、`futex_wait` 或检测到暂停/停止之前，会先归还许可并完成两步脱绑，保证 `suspend()` 零竞态。
- **原子排他按需启用与双层许可**：进程内的 `atomic_sync` 只有在首次映射 `/dev/xta64`、发布 `needs_atomic_sync` 产物或走独立无表入口时才启用，因此纯 A64 Uniform 执行全程零原子同步开销。x86/x64 跨 16 字节原子访存使用[进程内原子排他](x64-frontend.md#x64-原子访存与跨-16-字节排他路径)会话许可覆盖普通访存，外层 `RunControl` 则负责保持取码与映射稳定，两者都不改动共享 `ContextSlot` 协议。
- **晚到通知**：晚于入场检查才到达的通知由粘滞待处理标记接住；内部 `Interrupted` 会保留 Context 令牌，已经形成的 syscall 或故障照常交回 Sentry。
- **关闭语义**：先置位停止标志，再循环触发条件唤醒与内部通知，等所有执行线程真实退出后再逐一 join。如果停止无法兑现且还有活跃读者，就真实终止整个 Employee 进程，绝不释放活线程仍在使用的内存映射。

## 相关文档与验证入口

| 专题 / 验证 | 入口 |
|---|---|
| 取码、L1 Arena、L2 `SHC3`、跳转表与源码一致性 | [缓存与代码一致性](cache-and-coherence.md) |
| 16 KiB 子页虚拟化、平坦 PTE、`AliasPool` 与 Soft-MMU | [双宿主页虚拟化](subpage-virtualization.md) |
| Rust 单元与集成测试（`runtime::tests::{hosted,execution,native,x64_ordering}`） | 覆盖服务生命周期、跨 Source 全现场、真实故障与窗口尾页、`DC`/`IC`/`DSB`/`ISB`、映射编辑重验、正向优先级降权、`/dev/xta64` 跨 ISA 切换、`EXECUTION_ENTER_PACKED`/`native_code_bitmap`/`doorbell`、跨产物恢复，以及多核 x64 TSO 内存序 Litmus（支持 `SHIM_ORDERING_ROUNDS`） |
| 端到端设备与独立 Hosted 测试 | [tests/hosted](../../../tests/hosted/README.md) · [hosted-tests](../../../tests/hosted/hosted-tests/README.md) |
