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
| Bootstrap | 引导结构来自 `contracts/proto/`；静态协议区布局与状态机常量单源定义于 `contracts/abi/go/hosted`，经 `tools/hosted-abi` 在编译期生成给 Rust。冷构造校验 `protocol_file_offset`、`maximum_threads` 与基准 `base_nice = min(thread_priority, 19)` |
| 地址空间 | 首次承诺为零时申请 336 GiB 连续 VA，已有承诺则精确申请，上限受[跳转表](cache-and-coherence.md#原生分派跳转表与发布同步) 512 GiB 约束；两端设保护页，要求 4 KiB 宿主页，失败直接报错 |
| 协议区与映射服务 | `Attach` 在 `StubStart..StubEnd` 一次性固定整段 `ProtocolRegion`（Page 0 只读 `MappingRequest`，其余 RW 为 `MappingReply`/`DispatchQueue`/`ContextSlot[4096]`），启动 `a64-syscall` 线程后回报真实 PID/TID 与容量 |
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

映射编辑在 AS 锁下先判断是否影响已有代码。产物只取自 guest `EXEC` 页且宿主页从不带 `EXEC`，因此仅授予 `EXEC` 或仅改数据页的编辑不暂停执行线程，由内核在并发访存间原子切换映射；fork 后的地址空间重建大多走此无暂停路径。仅当编辑触及已有 `EXEC` 页、越出投影、首次启用 `/dev/xta64` 或整窗 `munmap` 时，才暂停全部执行线程。

| 编辑类型 | 处理 |
|---|---|
| 改变已有代码 | 暂停全部执行线程、提交映射、撤下相交产物的原生准入、释放已撤销产物、恢复执行 |
| 首次映射 `/dev/xta64` | 启用 `atomic_sync::enable_x64()`，暂停并排空此前跳过原子同步入口的纯 A64 线程，再提交映射并同步 `execution_isa` 与 `native_code_bitmap` |
| 整窗 `munmap`（空闲归池） | 暂停、释放 L1 代码区物理页与全部跳转表叶、清空 `x64_features`/`rewritten`/`execution_isa`/`native_code_bitmap`，并触发 `purge_thread_heap` 与 `request_collect()` |
| 只授予 `EXEC` | 持 AS 锁直接提交，撤下相交产物的原生准入并推进 `revision`，使新可读缺边重验 |
| 只改数据页 | 持 AS 锁直接提交 |
| 任一编辑导致映射不可用 | 先置不可撤销的停止状态并通知全部执行线程 |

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
- **原子排他按需启用**：进程内 `atomic_sync` 仅在首次映射 `/dev/xta64`（先经 `RunControl::suspend` 排空纯 A64 线程）或独立无表入口时进入读者槽，纯 A64 Hosted 执行零原子同步开销。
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
