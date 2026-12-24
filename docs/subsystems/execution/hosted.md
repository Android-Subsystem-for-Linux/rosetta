# shim 的 Hosted 执行

[文档目录](../../README.md) · [shim 概览](overview.md) · [代码生成](codegen.md) · [缓存与代码一致性](cache-and-coherence.md) · [asl 执行平台](../kernel/asl-platform.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/` · `contracts/abi/go/hosted/` · `contracts/aidl/executor/` · `tests/hosted/`

Hosted 是 shim 在 executor 进程中承接 `platform/asl` 的方式：经既定引导、单一连续共享协议区与控制连接，让 Go Sentry 把 A64 Context 交给 Rust 执行线程；执行线程取码、编译或复用产物、跨产物原生衔接，再通过亲和门铃把 syscall、故障和中断交回 Sentry。本页说明对象所有权、暂停、映射编辑与关闭；代码缓存和一致性分别见页末专题。

## 所有权与生命周期

### 跨语言接入与控制面

```mermaid
flowchart LR
    K["ExecutorRole（Kotlin）"] -->|"UniFFI: create_executor_binder()"| U["shim（Rust）"]
    U -->|"cxx::bridge 构造"| C["BnExecutor（C++ NDK Binder）<br/>IExecutor.aidl"]
    C -->|"+1 AIBinder*"| K
    K -->|"JNA libbinder_ndk.so<br/>toJavaBinder()"| IB["IBinder → 返回 Sentry"]
    S["Sentry（Go + cgo BpExecutor）"] -->|"IExecutor NDK Binder"| C
    C -->|"cxx 转发"| ES["EndpointState（Rust）"]
    ES --> EX["Executor（Rust 内部生命周期）"]
    S -->|"非阻塞信号 pipe"| EX
    S <-->|"asl 共享协议区（MappingChannel · DispatchQueue · ContextSlot）"| EX
```

- **跨语言边界**：`shim` 仅经 UniFFI 向 `ExecutorRole` 导出单个函数 `create_executor_binder(max_threads, trusted_uid, cache_dir) -> u64`（返回 `+1` 引用计数的 `AIBinder*` 地址）。Kotlin 侧经 JNA 调用 `libbinder_ndk.so` 将其翻转为 `IBinder` 交回 Sentry；`IExecutor` NDK Binder 由单源 `.aidl`（`aidl --lang=ndk --min_sdk_version=29`）生成 C++ 绑定，经 `cxx` 桥接至 Rust `EndpointState`（Go 与 Rust 均不导出手工 JNI 函数）。
- **Rust 侧控制接口**：`Executor` 对 Rust 侧（`EndpointState`、`hosted_peer` 与测试）公开 `open`、`ready`、`create_thread`、`files_updated`、`set_process_name`、`set_process_priority` 与 `close`（不经 UniFFI 导出），`close` 与 `Drop` 共用停止与线程 join 逻辑。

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

`Executor` 持有原生线程的 join、Wake 强引用和 `a64-syscall` 服务线程；线程只持 `Arc<State>`，不反向持有 `Executor`。

| 对象 | 发布、活期与失败 |
|---|---|
| Attach 的输入与输出 | 输入 `memoryFile` 与 `kill` pipe 两个 FD（[执行端信号](../ipc/executor-channel.md#执行端信号-pipe)）；负值、重复或配置失败都释放已接管的副本。成功时打开 `/proc/self/fd` 与 `/proc/self/limits` 经 `ExecutorAttachResult` 一次性移交给 Sentry 并在回包序列化后立即关闭本地副本，不常驻线程或 FD。一个进程只允许一次成功 Attach |
| Bootstrap | 结构只来自 `contracts/proto/`；静态协议区布局与状态机常量唯一定义于 `contracts/abi/go/hosted` 并由 `tools/hosted-abi` 在编译期生成给 Rust，冷构造校验运行时参数（`protocol_file_offset`、`maximum_threads`、`thread_priority ∈ -20..=20` 对应基准 `base_nice = min(thread_priority, 19)` 等） |
| 地址空间 | 初次承诺为零时申请 336 GiB 连续 VA，已有承诺则精确申请，都不能超过[跳转表](cache-and-coherence.md#原生分派跳转表与发布同步)覆盖的 512 GiB；两端保护页。失败返回实际错误，不降档。要求 4 KiB 宿主页 |
| 协议区与映射服务 | `Attach` 一次性在 `StubStart..StubEnd` 映射并固定整段 `ProtocolRegion`（Page 0 只读 `MappingRequest` + 其余 RW 的 `MappingReply`/`DispatchQueue`/`ContextSlot[4096]`），启动 `a64-syscall` 服务线程后报告真实 PID/TID 与容量 |
| 执行线程与优先级降权 | `createThread(threadId, interruptFd)` 单次 RPC 创建 pthread（`threadId < maximum_threads`），新线程设置信号 mask、altstack、中断 pipe 绑定（`F_SETOWN_EX`）、内部 Wake 登记、继承当前 `State.current_nice`（出生期在 `threads` 锁下与并发更新消除竞态）与 [seccomp](../../architecture/security.md)，成功后返回 TID 并直接进入 `DispatchQueue` / 亲和门铃消费循环。`set_process_priority(nice)` 仅接受 `[base_nice, 19]` 正向降权，持 `threads` 锁更新 `current_nice` 并对存活 `a64-exec-*` 调 `setpriority(PRIO_PROCESS, tid, nice)`（忽略 `ESRCH`，`EPERM`/`EACCES` 记告警不终止进程） |
| 执行现场 | `Frame` 归执行线程，Context 令牌只借用它：亲和快返（`DOORBELL_RUN_AFFINE_RET`）仅更新 `X0`；其余路径按 `LastOwnerTID` / `FlagFPDirty` / `collect_epoch` 决定是否重载 `FPState` |
| 基础设施失败 | executor 角色的服务意外结束会真实终止进程，使 Sentry 获得死亡确认，不保留假活的 TID |

## 原生控制通知

Sentry 的中断 pipe 由执行线程自行绑定（[执行端信号](../ipc/executor-channel.md#执行端信号-pipe)）；Hosted 另建内部 socketpair（`Wake`）用于暂停与停止。两种通知都置一个**粘滞的待处理标记**，保留到 Rust 确认为止。生成码之间没有共享的分派例程：线程处在原生代码中时，PC 总在某个产物内，信号处理按代码区登记表找回该产物，按其恢复点精确离场；PC 在 Rust 或离场汇编中时只留下标记，由下一次入场门检查。返回 Rust 后再确认通知、检查 `RunControl` 与 `ContextSlot.Interrupt`。

## 暂停、入场与关闭

`RunControl` 是一个本地原子命令字（停止 / 暂停）加按 64 B 缓存行隔离的每线程读者槽位（以 `SeqCst` 消除多核共享引用计数写争用并闭合 ARMv8.3 `+rcpc` 乱序窗口）。执行许可覆盖取码、编译和整条原生链；AS 锁只用于映射或快照。

映射编辑先在 AS 锁下判断是否改变已有代码：范围内已有 guest EXEC，或范围越出 guest 投影时，按下图暂停全部执行线程。产物只取自 guest EXEC 页，宿主页从不带 EXEC，所以只授予 EXEC 或只改数据页的编辑不改变任何已准入产物的来源：与上游 stub 一样在执行线程运行时直接提交，不暂停；并发访存由内核在新旧映射之间原子切换，故障照常交给 Sentry。fork 后的地址空间重建几乎全是数据编辑，这条路径避免每次编辑都排空执行线程。

| 编辑 | 处理 |
|---|---|
| 改变已有代码 | 暂停、编辑、撤下范围内产物的原生准入、释放已撤销产物、恢复 |
| 首次映射 `/dev/xta64` | 启用 `atomic_sync::enable_x64()` 并暂停排空此前跳过原子同步入口的纯 A64 执行线程 |
| 整窗 `munmap`（空闲归池） | 暂停、释放 L1 代码区物理页与全部跳转表叶、清空 `x64_features`/`rewritten`，并触发 `purge_thread_heap` 与 `request_collect()` |
| 只授予 EXEC | 持 AS 锁直接编辑，撤下范围内的原生准入，使新可读的缺边重验 |
| 只改数据页 | 持 AS 锁直接编辑 |
| 任一方式变为不可用 | 先置不可撤销的停止并通知；不暂停的路径下执行线程在收到通知前可能仍在运行 |

每次编辑后，仍可写可执行的 x64 监视页重新去掉宿主写权限，见[x64 自修改代码](cache-and-coherence.md#x64-自修改代码)。

改变已有代码的编辑保留暂停，不改用下文的产物撤销：内核在 mprotect/munmap 返回前完成 TLB 失效，此后任何线程都不能再执行旧页；只撤销时，仍在旧产物内循环的线程会继续执行已解除或已替换的代码，直到下一个产物出口。暂停只发生在这类编辑上。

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

暂停等待使用命令字上的 futex，没有周期超时。改变代码或授予 EXEC 的编辑无论结果（包括部分失败）都撤下范围内的原生准入；产物保留，下次从 Rust 入场时按实际字节与权限重验，未改变的直接重新准入。

每次从 Rust 入场的顺序是：`确认旧通知 → 检查暂停/停止 → 读取并清除 ContextSlot.Interrupt → 原生入口`。

- **亲和许可移交**：执行线程在亲和自旋与 `DOORBELL_RUN_AFFINE_RET` 续跑路径直接移交已持有的 `ExecutionPermit`（免重复获取/归还读者槽），在 `flush_code`/`flush_pending_ic`/`futex_wait` 或观测到暂停/停止前释放许可并完成两步脱绑，确保 `suspend()` 排空无竞态。
- **原子排他按需启用**：进程内 `atomic_sync` 仅在首次映射 `/dev/xta64` 启用 x86/x64（先强制 `RunControl::suspend` 排空）或独立无表入口时进入读者槽，纯 A64 Hosted 执行零原子同步开销；原生调用另持有[进程内原子排他](x64-frontend.md#x64-原子访存与跨-16-字节排他路径)会话许可覆盖普通访存，外层 `RunControl` 继续保证取码与映射稳定，两者不改共享 `ContextSlot` 协议。
- **晚到通知**：晚于检查到达的通知由待处理标记接住；内部 `Interrupted` 保留 Context 令牌，已形成的 syscall/故障照常回交。

关闭先置停止，再重复条件唤醒和内部通知，直到所有线程真实退出后逐一 join。无法兑现停止且仍有活读者时真实终止角色，不释放活线程正在使用的映射。

## 代码与缓存

| 需要了解 | 文档 |
|---|---|
| 来源读取、Arena 和磁盘复用 | [取码、L1 Arena 与 L2 持久缓存](cache-and-coherence.md#取码l1-arena-与-l2-持久缓存) |
| 跨产物跳转、发布、撤销与自修改代码 | [跳转表与源码一致性](cache-and-coherence.md#原生分派跳转表与发布同步) |

## 验证覆盖

库测试 `runtime::tests::hosted` 通过公开 Executor 与独立的 Sentry 侧映射驱动，覆盖真实服务、线程出生与关闭、跨 Source 全现场、真实故障与窗口尾页、RW 别名写码后 DC/IC/DSB/ISB 接续、调用区域内的 IC 撤销、映射编辑后重验、正向优先级降权（`priority`）与直通系统调用（`direct_syscall`）。

`runtime::tests::native` 覆盖跨产物衔接、按宿主 PC 找回产物的故障恢复、未准入目标的真实出口、跨核晚发布，以及出口查表与目标入口逐 PC 的真实 pipe 通知。普通程序端到端由 [hosted-tests](../../../tests/hosted/hosted-tests/README.md) 验证；命令见 [tests/hosted](../../../tests/hosted/README.md)。
