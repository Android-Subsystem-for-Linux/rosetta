# shim 的 Hosted 执行

[文档目录](../../README.md) · [shim 概览](overview.md) · [代码生成](codegen.md) · [缓存与代码一致性](cache-and-coherence.md) · [asl 执行平台](../kernel/asl-platform.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/` · `contracts/abi/go/hosted/` · `contracts/aidl/executor/` · `tests/hosted/`

Hosted 是 shim 在 executor 进程中承接 `platform/asl` 的运行形态。Go Sentry 经 NDK Binder 引导与单一连续共享协议区把 A64 Context 交给 Rust 执行线程；执行线程取码、编译或复用产物、跨产物原生衔接，再通过亲和门铃把 syscall、故障和中断交回 Sentry。本页说明对象所有权、暂停、映射编辑与关闭；代码缓存与一致性见页末专题。

## 所有权与生命周期

### 跨语言接入与控制面

```mermaid
flowchart LR
    K["ExecutorService（Kotlin）"] -->|"UniFFI: create_executor_binder()"| U["shim（Rust）"]
    U -->|"cxx::bridge 构造"| C["BnExecutor（C++ NDK Binder）<br/>IExecutor.aidl"]
    C -->|"+1 AIBinder*"| K
    K -->|"JNA libbinder_ndk.so<br/>toJavaBinder()"| IB["IBinder → 返回 Sentry"]
    S["Sentry（Go + cgo BpExecutor）"] -->|"IExecutor NDK Binder"| C
    C -->|"cxx 转发"| ES["EndpointState（Rust）"]
    ES --> EX["Executor（Rust 内部生命周期）"]
    S -->|"非阻塞信号 pipe"| EX
    S <-->|"asl 共享协议区（MappingChannel · DispatchQueue · ContextSlot）"| EX
```

- **UniFFI 入口**：`shim` 仅向 `ExecutorService` 导出单个函数 `create_executor_binder(max_threads, trusted_uid, cache_dir) -> u64`，返回带 `+1` 引用计数的 `AIBinder*` 指针值；Kotlin 侧经 JNA 调用 `libbinder_ndk.so` 转换为 `IBinder` 交回 Sentry。
- **NDK Binder 桥接**：`IExecutor` 由单源 `.aidl`（`aidl --lang=ndk --min_sdk_version=29`）生成 C++ 绑定，经 `cxx` 转发到 Rust `EndpointState`，Go 与 Rust 均不导出手工 JNI 函数。
- **Rust 内部控制接口**：`Executor` 仅对 Rust 侧（`EndpointState`、`hosted_peer` 与测试）公开 `open`、`ready`、`create_thread`、`files_updated`、`set_process_name`、`set_process_priority` 与 `close`，其中 `close` 与 `Drop` 共用停止与线程 join 逻辑。

### 进程内对象所有权

```mermaid
flowchart TB
    E["Executor：对外生命周期"] --> J["线程句柄与内部 Wake 表"]
    E --> C["kill 接收端"]
    E --> S["Arc&lt;State&gt; 共享状态"]
    J --> S
    S --> A["AddressSpace<br/>与文件资源表"]
    S --> M["ProtocolRegion<br/>MappingChannel · DispatchQueue · ContextSlot"]
    S --> R["RunControl<br/>本地命令与执行许可"]
    S --> B["Code<br/>产物目录与 24 MiB Arena"]
    B --> X["entries<br/>Executable 强所有权"]
    B --> N["JumpTables<br/>每 ISA 非拥有两级入口表"]
```

`Executor` 持有原生线程的 join、Wake 强引用与 `a64-syscall` 服务线程；工作线程只持 `Arc<State>`，不反向持有 `Executor`。

| 对象 | 发布、活期与失败语义 |
|---|---|
| Attach 输入与输出 | 接收 `memoryFile` 与 `kill` pipe 两个 FD（[执行端信号](../ipc/executor-channel.md#执行端信号-pipe)）；非法或配置失败时释放已接管副本。成功时打开 `/proc/self/fd` 与 `/proc/self/limits` 经 `ExecutorAttachResult` 一次性移交 Sentry 并立即关闭本地副本。单进程仅允许一次成功 Attach |
| Bootstrap | 引导结构来自 `contracts/proto/`；静态协议区布局（`GuestPageSize = 4096`、`ProtocolAlign = 16384`、`ProtocolBytes = 0x814000`）与状态机常量单源定义于 `contracts/abi/go/hosted`，经 `tools/hosted-abi` 在编译期生成给 Rust。冷构造校验 `protocol_file_offset` 与 `minimum_capacity` 均按 16 KiB 对齐、`maximum_threads` 及基准 `base_nice = min(thread_priority, 19)` |
| 地址空间 | 支持 **4 KiB 与 16 KiB 宿主内核**（拒绝其余宿主页尺寸如 64 KiB），客体逻辑页固定为 4 KiB。首次承诺为零时申请 312 GiB 连续 VA，已有承诺则精确申请（上限受[跳转表](cache-and-coherence.md#原生分派跳转表与发布同步) 512 GiB 约束）；`capacity >= 1 GiB` 的宿主窗口两端各设 4 GiB `PROT_NONE` 保护带（总保留 320 GiB），防止负规范地址回绕命中平坦 PTE 表等宿主元数据 |
| 协议区与映射服务 | `Attach` 在 `StubStart..StubEnd` 一次性固定整段 16 KiB 对齐的 `ProtocolRegion`（`0x0000` 只读 `MappingRequest`、`0x4000` RW `MappingReply`、`0x8000` RW `DispatchQueue`（`0x9000` B）、`0x14000` RW `ContextSlot[4096]`（`0x800000` B），总计 `0x814000` B），启动 `a64-syscall` 线程后回报真实 PID/TID 与容量 |
| 执行线程创建 | `createThread(threadId, interruptFd)` 创建 pthread（`threadId < maximum_threads`），依次完成信号屏蔽、独立信号栈、中断 pipe `F_SETOWN_EX`、Wake 登记、`threads` 锁下继承 `current_nice` 与安装 [seccomp](../../architecture/security.md)，返回 TID 并进入消费循环 |
| 优先级正向降权 | `set_process_priority(nice)` 仅接受 `[base_nice, 19]` 正向降权，持 `threads` 锁更新 `current_nice` 并对存活 `a64-exec-*` 调用 `setpriority(PRIO_PROCESS, tid, nice)`；忽略 `ESRCH`，`EPERM`/`EACCES` 记告警而不终止进程 |
| 执行现场 | `Frame` 归执行线程，Context 令牌仅借用它；亲和快返（`DOORBELL_RUN_AFFINE_RET`）只更新 `X0`，其余路径按 `LastOwnerTID`、`FlagFPDirty` 与 `collect_epoch` 决定是否重载 `FPState` |
| 基础设施失败 | executor 角色的服务意外退出时会真实终止进程，让 Sentry 立即确认死亡，不留假活 TID |

## 原生控制通知

Sentry 的中断 pipe 由执行线程自行绑定（[执行端信号](../ipc/executor-channel.md#执行端信号-pipe)），Hosted 另建内部 socketpair（`Wake`）用于暂停与停止。两类通知统一置位**粘滞待处理标记**，保留至 Rust 确认：

- **PC 在生成码内**：执行端没有共享原生分派例程，信号处理器按代码区登记表定位当前产物并依恢复点精确离场。
- **PC 在 Rust 或离场汇编内**：处理器仅留下待处理标记，由下一次入场门检查；返回 Rust 后再统一确认通知并核对 `RunControl` 与 `ContextSlot.Interrupt`。

## 暂停、入场与关闭

`RunControl` 由本地原子命令字（停止 / 暂停）与按 64 B 缓存行隔离的每线程读者槽位组成，使用 `SeqCst` 消除多核共享引用计数争用并闭合 ARMv8.3 `+rcpc` 乱序窗口。执行许可覆盖取码、编译与整条原生执行链，AS 锁仅用于映射编辑或快照读取。

映射编辑在 AS 锁下先判断是否影响已有代码与共享别名槽。产物只取自 guest `EXEC` 页且宿主页从不带 `EXEC`，因此 4 KiB 宿主上仅授予 `EXEC` 或仅改数据页的编辑不暂停执行线程，由内核在并发访存间原子切换映射；fork 后的地址空间重建大多走此无暂停路径。当编辑触及已有 `EXEC` 页、越出投影、首次启用 `/dev/xta64`、整窗 `munmap`，或在 16 KiB 宿主上触发 `edit_requires_pre_suspend`（无法仅靠单次宿主映射原子撤销曾授权给其他线程的共享别名 VA 或涉及 `interwork` 路径）时，必须先经 `RunControl::suspend()` 暂停全部执行线程。

| 编辑类型 | 处理 |
|---|---|
| 改变已有代码 / `edit_requires_pre_suspend` | 暂停全部执行线程、提交映射（含 16 KiB 宿主页重调和）、撤下相交产物的原生准入、释放已撤销产物、恢复执行 |
| `ProtectIfMapped` 降权 | `AddressSpace::protect` 仅处理单 PMA 降权：静默跳过 `Ledger` 空洞（不报 `ENOMEM`）、拒绝 `prot == 0`（`EINVAL`）与提权（`EACCES`）、保留 `Ledger` 中的逻辑 `PROT_EXEC`；提权与混合权限变更由 Sentry 走 `MapFile` 路径 |
| 首次映射 `/dev/xta64` 或纯 A64 `needs_atomic_sync` | 按需启用 `atomic_sync`（先经 `RunControl::suspend()` 排空此前跳过原子同步入口的线程），再提交映射或发布需串行化的 A64 Soft-MMU 原子产物 |
| 整窗 `munmap`（空闲归池） | 暂停、释放 L1 代码区物理页与全部跳转表叶、在 16 KiB 宿主对平坦 PTE 表执行 `MADV_DONTNEED` 并单次重置 `AliasPool`、清空 `x64_features`/`rewritten`/`execution_isa`/`native_code_bitmap`/`deopt_pcs`，并触发 `purge_thread_heap` 与 `request_collect()` |
| 只授予 `EXEC` | 持 AS 锁直接提交（若 `edit_requires_pre_suspend` 为真则先暂停），撤下相交产物的原生准入并推进 `revision`，使新可读缺边重验 |
| 只改数据页（非预暂停） | 持 AS 锁直接提交 |
| 任一编辑导致映射不可用 | 先置不可撤销的停止状态并通知全部执行线程 |

### 16 KiB 宿主子页虚拟化

在 4 KiB 宿主内核上，guest 投影直接 1:1 落入主窗口，不分配子页表或别名池。在 16 KiB 宿主内核上，4 KiB 客体页与 16 KiB 宿主页解耦，通过三项协作机制保持完整 4 KiB Linux 权限与映射语义：

- **平坦 4 KiB PTE 表（624 MiB 懒分配）**：按 4 KiB guest 页号索引（每项 8 字节，覆盖至多 312 GiB 窗口）。高 52 位存储相对主窗口的有符号页增量 `(host_4k_va - (B + guest_4k_va)) & !0xfff`，低 12 位编码有效权限与状态（`EFF_R`、`EFF_W`、`LOGICAL_{R,W,X}`、`MAPPED`、`WATCHED`、`ALIAS_RESIDENT`、`TRANSITION`、`NON_UNIFORM`）。全零 PTE（`PTE == 0`）不占用物理内存，表示直接走主窗口硬件访问。
- **128 MiB `AliasPool`**：为无法直接合入 16 KiB 主窗口的 4 KiB 混合子页分配 16 KiB 别名槽。相同 `(FileResource, host_off_16k, writable, shared)` 经 `AliasKey` 与连续区段合并去重；私有匿名/文件写时复制（`private_dirty`）槽固定保留至解映射；槽位活跃引用归零时立即重置并释放 `Arc<FileResource>`，先进入 `PROT_NONE` 隔离队列待下次 `RunControl::suspend()` 排空后复用。VMA 配额读取 `/proc/sys/vm/max_map_count`（SELinux 拒读时回退 8192），满额时在锁外经 `Entry::EvictAliasPool` 暂停并淘汰最冷 25% 可驱逐槽。
- **4 态宿主页调和机 `reconcile_host_page(H)`**：每张 16 KiB 宿主页根据其 4 个 4 KiB 子页状态统一收敛为四种形态，并与 `watch.rs` 融合（所有代码/数据写监视仅改子页 `watched` 位并重调和；需暂停的场景经 `Entry::WatchSuspend` 严格遵守 `RunControl::edit -> State::space -> State::code` 锁序）：

| 状态 | 条件 | 主窗口权限 | 平坦 PTE 策略 |
|---|---|---|---|
| `Empty` | 4 子页均未映射 | `PROT_NONE` | 全 `0`（直报 `SEGV_MAPERR`） |
| `Uniform` | 4 子页全映射、同底层资源、连续且 16 KiB 相位对齐、有效宿主权限一致（含 `[vvar+vdso]` 等 `R`+`RX` 同源合并） | 16 KiB 直映 | 全 `0`（零别名槽、零 RSS、原生全速） |
| `MixedSameBacking`（M1） | 4 子页全映射可读、共享同一 16 KiB 对齐底层身份（允许 `MAP_PRIVATE` 只读与 `MAP_SHARED` 可写混排） | 交集 `PROT_READ` | `RO`/`RX`/`RW+WATCHED` 保持 `PTE = 0`（读直走主窗）；仅未监视 `RW` 子页指向可写别名槽，避免 16 KiB 假共享写风暴 |
| `MixedDisjoint`（M2） | 含空洞、`PROT_NONE`、多源 FD、非连续偏移或相位错位 | `PROT_NONE` | 空洞写 `0`；已映射子页指向 `AliasPool` 槽或置 `NON_UNIFORM` 触发懒建槽 |

- **全旁路一致性**：`Gate`（`read`/`write`/`check_doorbell`/`resident`）在 16 KiB 模式下按 4 KiB 查平坦 PTE 分段读写；`source.rs` 逐 4 KiB 切块取码并按 4 KiB EOF 截断，对已驱逐的只读/共享别名槽回退 `pread`；`shim_interwork_bridge_direct` 与 `shim_native_check_guarded` 均支持按平坦 PTE 解析落在 M2 页中的 `stack_record`、`ExecutionStateView` 与 `PEB->EcCodeBitMap`（`PTE == 0` 零额外访存）。

每次映射编辑成功后，Hosted 会同步最新的 `execution_isa` 与 `native_code_bitmap`，并将仍可写可执行的 x86 / x64 监视页重新去掉宿主写权限，见[x86 与 x64 自修改代码](cache-and-coherence.md#x86-与-x64-自修改代码)。

改变已有代码的编辑必须暂停执行线程，而不能只做[产物撤销](cache-and-coherence.md#原生分派跳转表与发布同步)：内核在 `mprotect`/`munmap` 返回前完成 TLB 失效，此后任何线程都不能继续执行旧页；若只撤销入口，已在旧产物循环内的线程会继续跑旧代码直到下一个产物出口。

改变已有代码的编辑顺序：

```mermaid
sequenceDiagram
    participant S as syscall 服务
    participant R as RunControl
    participant T as 执行线程
    participant A as AddressSpace / Code
    S->>R: 发布 PAUSE
    S->>T: 通知 Wake
    T->>T: 精确恢复 Frame / PC
    T->>R: 归还执行许可
    S->>R: 取得写许可
    S->>A: 编辑映射（含已提交的失败前缀）
    S->>A: 撤下范围内的原生准入，释放已撤销产物
    S->>R: 清 PAUSE，唤醒等待者
    T->>R: 重新取得许可，按恢复 PC 继续
```

暂停等待使用命令字上的 futex，无周期轮询。无论编辑完全成功还是部分失败，只要涉及代码改变或授予 `EXEC` 均撤下相交产物的原生准入；产物本身保留在目录中，下次从 Rust 入场时按实际字节与权限重验，未变化者直接重新准入。

每次从 Rust 入场的固定顺序为：`确认旧通知 → 检查暂停/停止 → 读取并清除 ContextSlot.Interrupt → 原生入口`。

- **亲和许可移交**：亲和自旋与 `DOORBELL_RUN_AFFINE_RET` 续跑直接移交已持有的 `ExecutionPermit`，省去重复加解锁读者槽；进入 `flush_code`、`flush_pending_ic`、`futex_wait` 或检测到暂停/停止前释放许可并完成两步脱绑，确保 `suspend()` 无竞态。
- **原子排他按需启用**：进程内 `atomic_sync` 在首次映射 `/dev/xta64`、发布 `needs_atomic_sync` 为真的 A64 Soft-MMU 原子/独占产物（均先经 `RunControl::suspend` 排空执行线程）或独立无表入口时进入读者槽；纯 A64 Uniform 执行零原子同步开销。
- **双层许可职责**：x86/x64 跨 16 字节原子访存使用[进程内原子排他](x64-frontend.md#x64-原子访存与跨-16-字节排他路径)会话许可覆盖普通访存，外层 `RunControl` 保持取码与映射稳定，两者均不修改共享 `ContextSlot` 协议。
- **晚到通知**：晚于入场检查到达的通知由粘滞待处理标记接住；内部 `Interrupted` 保留 Context 令牌，已形成的 syscall 或故障照常回交。

关闭流程先置停止，再循环触发条件唤醒与内部通知，待全部线程真实退出后逐一 join。若停止无法兑现且仍有活读者，真实终止角色进程，绝不释放活线程仍在使用的映射。

## 代码与缓存

| 需要了解 | 文档 |
|---|---|
| 来源读取、L1 Arena 与 L2 持久缓存 | [取码、L1 Arena 与 L2 持久缓存](cache-and-coherence.md#取码l1-arena-与-l2-持久缓存) |
| 跨产物跳转、发布、撤销与自修改代码 | [跳转表与源码一致性](cache-and-coherence.md#原生分派跳转表与发布同步) |

## 验证覆盖

- **`runtime::tests::hosted`**：经公开 `Executor` 与独立 Sentry 侧映射驱动，覆盖服务生命周期、跨 Source 全现场、真实故障与窗口尾页、RW 别名写码后 `DC`/`IC`/`DSB`/`ISB` 接续、调用区域 `IC` 撤销、映射编辑重验、正向优先级降权（`priority`）与直通系统调用（`direct_syscall`）。
- **`runtime::tests::execution`**：覆盖 `/dev/xta64` 执行映像、跨 ISA 切换、`EXECUTION_ENTER_PACKED` 零拷贝入场、`native_code_bitmap` 热/冷检测与 `ExecutionStateView.doorbell` 协作打断。
- **`runtime::tests::native`**：覆盖跨产物衔接、按宿主 PC 找回产物的故障恢复、未准入目标真实出口、跨核晚发布以及逐原生 PC 真实 pipe 通知。

普通程序端到端验证见 [hosted-tests](../../../tests/hosted/hosted-tests/README.md)，执行命令见 [tests/hosted](../../../tests/hosted/README.md)。
