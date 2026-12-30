# Executor 通道与映射文件协议

[文档目录](../../README.md) · [Binder 协议](binder.md) · [原生绑定](native-bindings.md) · [asl 执行平台](../kernel/asl-platform.md) · [子页虚拟化](../execution/subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`contracts/aidl/executor/` · `contracts/abi/go/hosted/` · `runtime/sentry/go/pkg/hosted/` · `runtime/executor/rust/`

**Sentry（Go）与 executor（Rust）运行在两个独立的 Android 进程中。除了执行热路径共用的共享内存协议区（见 [asl 执行平台](../kernel/asl-platform.md)），两者还通过两条专用控制通道协作：**

1. **单向 NDK Binder 控制面（`IExecutor`）**：由 Sentry 调用 executor。建链时一次性交付引导配置与 `memoryFile`/`kill` FD，换回 `ExecutorReady` 以及绑定了内核 `struct pid` 的 `/proc/self/{fd,limits}` 只读 FD；后续还承载线程创建、映射 FD 交付与退役，以及 `oneway` 进程名与优先级同步，并通过 `AIBinder_linkToDeath` 监测执行端意外死亡。
2. **非阻塞内核信号 pipe**：专门用于触发执行线程中断（`SIGCHLD`）和整进程强制终止（`SIGKILL`），由内核 `F_SETOWN_EX` 直接绑定目标线程或进程的 `struct pid`，发信号只需一次 `write`，不走 Binder 往返。

```mermaid
flowchart LR
    S["Sentry Go · BpExecutor + procfs 采样器"]
    E["executor Rust · BnExecutor + 文件表"]
    S -->|"IExecutor NDK Binder：attach · createThread · filesUpdated · oneway 名称/优先级"| E
    E -->|"ExecutorReady · /proc/self/{fd,limits} · TID · applied_revision"| S
    S -->|"非阻塞信号 pipe：SIGCHLD 中断 · SIGKILL 终止"| E
    S <-->|"platform/asl 共享协议区（MappingChannel · DispatchQueue · ContextSlot）"| E
```

---

## 引导消息与就绪握手

引导配置（`ExecutorBootstrap`）、就绪结果（`ExecutorReady`）与 FD 变更批次（`FilesUpdate`）统一定义在 `contracts/proto/asl/hosted/executor.proto`，由 Go 与 Rust 直接使用生成类型，不经 Kotlin 编解码；静态协议区布局（`ProtocolBytes = 0x814000`、`ProtocolAlign = 16 KiB`）见 [asl 执行平台](../kernel/asl-platform.md)。持久化翻译缓存目录来自 Kotlin 的 `Context.codeCacheDir`，在 `ExecutorService` 构造 `IExecutor` 端点时直接传给 Rust（见[缓存与代码一致性](../execution/cache-and-coherence.md)），不放进引导 PB。

| `ExecutorBootstrap` 字段 | 类型 | 含义与校验边界 |
|---|---|---|
| `minimum_capacity` | `uint64` | 承诺的最小 guest 窗口容量（须按 `ProtocolAlign` / 宿主页对齐） |
| `protocol_file_offset` | `uint64` | 单一连续协议区在引导 `memoryFile` 中的偏移（须按 `ProtocolAlign = 16 KiB` 对齐） |
| `memory_file_id` / `memory_descriptor_id` | `int32` / `uint64` | Sentry 引导 MemoryFile FD 编号与本次引导资源编号（建立序号 0 关联） |
| `deep_sleep_ticks` | `uint64` | 执行端亲和自旋深睡阈值（单核为 0） |
| `maximum_threads` | `uint32` | 执行线程上限（`1..=128`，线程编号 `0..maximum_threads-1`） |
| `hwcap1` | `uint64` | 宿主指令能力位 |
| `thread_priority` | `int32` | 执行线程初始优先级（`-20..=20`，基准 `base_nice = min(thread_priority, 19)`） |

| `ExecutorReady` 字段 | 类型 | 含义 |
|---|---|---|
| `capacity` | `uint64` | 实际保留的原生 guest 窗口容量 |
| `pid` / `syscall_tid` | `int32` / `int32` | Executor PID 与 `a64-syscall` 辅助线程 TID |

### 连接建立、AIDL 接口与 FD 交接

1. **接管 Binder 与防悬垂死亡监听**：Go 侧通过 `SentryHostProxy.SpawnExecutor` 拉起执行端并保留 `EmployeeRef` 重要绑定，再经 `SpawnedExecutor.TakeBinder` 一次性接管带 `+1` 引用计数的 `AIBinder*` 构造 `BpExecutor`。为了规避 Android API 29 缺少 `setOnUnlinked` 时可能出现的回调悬垂，使用进程级单例 `DeathRecipient` 配合 64 位令牌表挂接 `AIBinder_linkToDeath`。
2. **`attach` 与双端 FD 交接**：调用 `IExecutor.attach` 时零 `dup` 借用 `memoryFile` 和 `kill` FD；服务端 `BnExecutor` 以 `F_DUPFD_CLOEXEC` 复制为 `OwnedFd`，初始化地址空间和 `a64-syscall` 线程后，打开自己的 `/proc/self/{fd,limits}` 经 `ExecutorAttachResult` 移交给 Sentry 并关闭本地副本。
3. **初始采样与失败收尾**：Sentry 接管 procfs FD 后立即执行一次同步初始采样。如果失败发生在 `attach` 完成前（终止 pipe 尚未就绪），走 `Abort` 路径先调 `EmployeeHost.stop` 再等 `EmployeeControl` Binder 死亡；否则直接关闭终止 pipe 与 procfs FD，走 `Detach` 等进程死亡（见[最终退役](../process/lifecycle.md#最终退役)）。同一 Sentry 内空闲借出与归还复用池时，不需要重新 `attach`。

| AIDL 方法（`IExecutor.aidl`） | 传输与返回语义 |
|---|---|
| `attach(byte[] config, PFD memoryFile, PFD kill)` | 同步返回 `ExecutorAttachResult`（`ExecutorReady` + `/proc/self/{fd,limits}` 只读 FD） |
| `createThread(long threadId, PFD interrupt)` | 同步创建 `a64-exec-*` 线程，完成信号 pipe 绑定、继承 `current_nice` 与安装 seccomp 后返回内核 TID |
| `filesUpdated(byte[] update, PFD[] fds)` | 同步原子提交 FD 导入、关联更新与退役批次，返回 `applied_revision` |
| `oneway setProcessName(byte[] name)` | 单向 FIFO 保序，无需等待回复 |
| `oneway setProcessPriority(int nice)` | 单向 FIFO 保序，无需等待回复 |

### `SetProcessName`

每当任务创建/恢复、`exec` 成功、代表进程改名/离开，以及地址空间归还空闲池（重置为 `swapper`）时，Sentry 会更新目标进程名（最多 15 字节，不含 NUL，允许非 UTF-8）。每个地址空间只保留最新待发的名称，由回收协程串行发送，发送时不持有 task 锁、池锁或映射锁；Rust 服务端在 Binder 线程直接写线程组 leader 的 `comm` 和原始 `argv` 区，写入出错只记日志。

### `SetProcessPriority`

把客体的正向降权同步给对应地址空间里所有存活的 `a64-exec-*` 线程（策略映射与多活跃线程组合并规则见 [asl 执行平台](../kernel/asl-platform.md#进程模型池化与自适应轮询)）。目标 nice 值由回收协程合批串行发送（无降权时零 RPC），归池时重置回 `baseNice`。Rust 服务端校验值在 `[base_nice, 19]` 范围内，在 `threads` 锁下更新 `current_nice`（新线程自动继承）并调用 `setpriority(PRIO_PROCESS, tid, nice)`，忽略线程刚退出的 `ESRCH`，遇 `EPERM`/`EACCES` 只记告警。

---

## 映射文件协议与闲置缓存

因为 Sentry 与 executor 位于不同进程，FD 编号只在各自进程内有效，所以 Sentry 在经 `MappingChannel` 发送 `mmap` 前，必须先通过 `IExecutor.filesUpdated` 交付真实文件引用。如果每次解映射都立刻关 FD、下次映射再重传，热路径开销太大；一直留着不关又容易耗尽 FD 触发 `EMFILE`。因此，Sentry 通过**自适应闲置缓存 + 本地 procfs FD 压力采样**动态保留或批量退役已交付的 FD。

```mermaid
sequenceDiagram
    participant M as Sentry 映射线程
    participant E as executor 文件表 · BnExecutor
    participant C as Sentry 回收协程 · reclaimFiles
    participant K as 内核 procfs · /proc/exec/{fd,limits}
    M->>M: mappingMu 内核对 FileKey 与访问模式
    opt 首次映射或只读升级为可写
        M->>E: IExecutor.filesUpdated(导入/更新关联 + 最多 64 FD)
        E-->>M: applied_revision
    end
    M->>E: MappingChannel mmap 消息 · futex
    E-->>M: 映射回复或真实 errno
    M--)C: pressureWake 非阻塞重置 50 ms 合批定时器
    C->>K: 锁外 lseek+getdents64 与 read 采样 open_count / soft_limit
    K-->>C: 最新 host.Snapshot 预算
    C->>C: 显著变化时持 mappingMu 调整闲置上限并收集待退役 ID
    C->>E: 独立或随导入附带 filesUpdated 退役批次
```

### 核心身份模型与复用边界

| 概念 | 契约与边界 |
|---|---|
| `FileKey` | Sentry 内用 `(memmap.File 对象, DataFD 数字)` 唯一标识打开的文件源。持有 Go 对象引用可防止身份被复用，且不跨进程传指针；新对象或新数字组成新 `FileKey`，必须先替换关联 |
| `source_fd` / `descriptor_id` | `source_fd` 是 `DataFD` 数字，用作 `mmap` 参数；`descriptor_id` 是单调递增、永不复用的已交付 FD 引用 ID |
| `access_mode` 与权限升级 | 冷路径上对固定 FD 调一次 `F_GETFL` 检查访问权限。同 `FileKey` 权限足够时直接发 `mmap`（零 `dup`/`fstat`/RPC）；只有只读引用遇到可写映射时，才在冷路径重新固定并升级交付，如果底层本身不可写则由实际 `mmap` 返回真实 `errno` |
| 底层内容身份 | 普通文件按 `dev/ino` 和偏移记录内容身份，供 DBT 做代码别名关联，但**不用于**合并不同打开描述的 FD；只有文件块大小超宿主页时才调 `fstatfs` 拒绝 `hugetlbfs` |
| 生命周期边界 | 沿用上游 `AddressSpace.MapFile` 持有页引用的约定与默认一致性假设；活连接不跨 [checkpoint 与 restore](../kernel/checkpoint.md) 存续；16 KiB 宿主上的 `ProtectIfMapped` 与混合子页映射见[子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容) |

### `FilesUpdated` 批次契约

`FilesUpdate` 批次携带版本号 `base_revision` / `revision`，以及四类变更数据：新导入的 `descriptors`（含 `id`、`fd_index` 与 `kind`，区分普通文件与 `DESCRIPTOR_KIND_EXECUTION_IMAGE`）、关联更新 `upsert`（`source_fd -> descriptor_id`）、待清理的 `removed` / `retired`，以及随 Binder 传入的 `fds`（发送侧零 `dup` 借用，每批上限 64 FD，不限制活跃资源总数）。接收端先把整批 FD 与内容身份全部准备好再原子提交：收到重复批次直接关掉多余 FD，遇版本号缺口或非法关联保持原状；仅当本批包含退役项时才遍历校验关联。FD 更新与 `mmap` 统一由 `mappingMu` 串行化，等待 RPC 时不持有目录锁。

### 区间引用跟踪、自适应预算与 procfs 压力采样

- **区间跟踪与延迟关闭**：hosted 层维护私有区间索引（`google/btree`），只记录成功建立的映射和使用量；遇到 `MAP_FIXED`、部分 `unmap` 或匿名覆盖时按受影响区间精确更新。活跃、在途和引导引用不参与淘汰。退役只从执行端资源表移除引用，如果底层文件仍被映射或 DBT `Arc` 持有，会延迟到最后一个引用释放时再关闭。
- **零常驻开销的 procfs 采样**：`attach` 交付的 `/proc/self/{fd,limits}` 只读 FD 直接绑定内核 `struct pid`，既不受 PID 复用影响，也兼容 `hidepid=2` 和 non-debuggable release。所有 `lseek` + `getdents64` 和 `read` 采样都在 `mappingMu` 锁外完成——哪怕执行端已经触发 `EMFILE` 或软上限降为 0，Sentry 依然可以继续采样并下发纯退役批次帮它恢复。执行端退出期间若遇僵尸进程或回收错误（0 字节、`ENOENT`、`ESRCH`），只会退避跳过，死亡感知唯一以 `AIBinder_linkToDeath` 为准。

| 压力档位 | 进入条件（空余 FD 数，保留余量 64） | 恢复门槛 | 本地采样间隔 |
|---|---|---|---|
| 紧急 | ≤ 64 | ≥ 128 | 50 ms |
| 紧张 | ≤ `max(128, 软上限 / 8)` | ≥ `max(256, 软上限 / 4)` | 250 ms |
| 正常 | 超过上述门槛 | — | 活动后 250 ms，稳定时倍增退避至 30 s |

- **自适应闲置上限与批量退役**：闲置引用初始目标为 64 份，实时上限按 `max(0, current_idle + soft_limit - open_count - 64)` 动态计算。闲置顺序由 `simplelru` 维护；模型层通过多候选影子模型（8192 长度有界统计指纹）每 64 次请求评估一次，在固定 LRU 与 LIRS 策略间切换——只有收益相近且命中覆盖 ≥ 90% 时才缩容，遇到硬 FD 压力立刻压低到 0。待退役 ID 优先随下次必要导入合并发送，当累积达到 `min(64, max(1, 目标容量 / 8))`、最老的等满 100 ms 或压力下调时，由 `reclaimFiles()` 独立发出一批。`Release` 只确认已登记的待退役 ID，其余闲置引用随空闲 executor 保留。

---

## 执行端信号 pipe

Sentry 通过非阻塞管道（pipe）触发内核向目标执行线程或进程发信号：发送只需一次 `write`，不用等 Binder 回复；`F_SETOWN_EX` 直接保存内核 `struct pid` 引用，彻底消除 PID/TID 复用误杀窗口。

```mermaid
sequenceDiagram
    participant S as Sentry Go
    participant B as IExecutor · NDK Binder
    participant E as executor 执行线程
    participant K as Linux 内核
    S->>S: pipe2(O_NONBLOCK | O_CLOEXEC) 并设容量为 HostPageSize
    S->>B: createThread(threadId, pipe 读端)
    B->>E: dup_borrowed 移交读端 FD
    E->>K: F_SETOWN_EX(F_OWNER_TID, 自身 TID) + F_SETSIG(SIGCHLD) + O_ASYNC
    E-->>S: 返回已绑定就绪的执行线程 TID
    S->>S: 置 ContextSlot.Interrupt = 1 并读取 OwnerTID
    S->>K: write(pipe 写端, 1 字节)
    K->>E: 投递 SIGCHLD
    E->>E: 信号处理器排空 pipe 并置粘滞 pending 标记
```

| 端点 | 建立时机与绑定对象 | 信号 | 释放时机 |
|---|---|---|---|
| 执行线程中断 | 每次 `createThread` 交付读端，新 `a64-exec-*` 线程绑定自身（`F_OWNER_TID`） | `SIGCHLD` | 执行线程退出释放读端；地址空间最终退役释放写端 |
| 强制终止 | `attach` 交付读端，执行端绑定自身进程（`F_OWNER_PID`） | `SIGKILL`（终结整进程） | 执行端对象回收释放读端（`stop` 不提前关闭）；地址空间退役释放写端 |

- **容量与错误处理**：管道交付前按当前宿主页通过 `F_SETPIPE_SZ` 设定容量（`os.Getpagesize()`，4 KiB 或 16 KiB），接收线程注册时一次性分配同容量排空缓冲，保证 `SIGCHLD` 处理器非阻塞排空（遇 `EINTR` 重试）全程零分配。写端遇 `EAGAIN` 按信号已合并成功处理，遇 `EPIPE` 映射为 `ESRCH`；关闭 `SIGKILL` pipe 写端会借 `POLL_HUP` 触发内核 `SIGKILL`，只用于最终退役或失败清理路径。Sentry 用读写锁保护写入与关闭，防止并发关闭后 FD 编号复用导致误写；空闲借出与归还时保留全部信号端点。
