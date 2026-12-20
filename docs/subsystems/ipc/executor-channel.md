# Executor 通道与映射文件协议

[文档目录](../../README.md) · [Binder 协议](binder.md) · [原生绑定](native-bindings.md) · [asl 执行平台](../kernel/asl-platform.md) · [术语表](../../guide/glossary.md)

> 对应代码：`contracts/aidl/executor/` · `contracts/abi/go/hosted/` · `runtime/core/go/sentry/pkg/hosted/` · `runtime/core/rust/`

**Sentry 与 executor 位于不同 Android 进程，两者之间有两条分工明确的专用通道，而 guest syscall 与上下文切换热路径走 `platform/asl` 单一连续共享内存协议区与 futex：**

1. **NDK Binder 引导与单向控制（`IExecutor`）**：一次性交付 `ExecutorBootstrap` 与 `memoryFile` / `kill` FD，返回 `ExecutorAttachResult`（`ExecutorReady` 与绑定执行端内核 `struct pid` 的 `/proc/self/fd`、`/proc/self/limits` 只读 FD），并承载线程创建（`createThread`）、映射 FD 同步与闲置回收（`filesUpdated`）、宿主进程名更新（`oneway setProcessName`）及执行线程正向降权同步（`oneway setProcessPriority`），同时通过 `AIBinder_linkToDeath` 感知执行端意外死亡。
2. **非阻塞内核信号 pipe**：承载执行线程中断（`SIGCHLD`）与整进程强制终止（`SIGKILL`），内核直接绑定原线程/进程 `struct pid`，不经 Binder 往返。

---

## 引导消息与就绪握手

**引导配置和就绪结果各只有一份 proto 定义（`contracts/proto/asl/hosted/executor.proto`）。Go 与 Rust 直接使用生成类型，不经 Kotlin 编解码；FD 与 `IExecutor` 端点随 NDK Binder 事务直传。**

```mermaid
flowchart TB
    Schema["contracts/proto/asl/hosted/executor.proto"] --> Go["Go 生成类型"]
    Schema --> Rust["prost 生成类型"]
    Go -->|"一次 PB 编码 + 借用 FD<br/>cgo + AIDL NDK BpExecutor"| Engine["cxx.rs + AIDL NDK BnExecutor<br/>dup_borrowed 接管 OwnedFd"]
    Rust -.-> Engine
```

`ExecutorBootstrap` 只携带单次附着的运行时参数，不包含 Android 组件、槽位或执行端选定的实际基址；静态协议区布局与状态机常量由 `tools/hosted-abi` 在编译期从 `contracts/abi/go/hosted` 直接生成给 Rust。缓存目录来自 Kotlin 的 `Context.codeCacheDir`，由 `ExecutorTrade` 在构造 `IExecutor` 端点时传入 Rust（桥接机制见[原生绑定 — Kotlin ↔ Rust](native-bindings.md#kotlin--rustuniffi-033-与-aidl-ndk-binder)），不进入 Go 构造的 PB，见[持久缓存与一致性](../execution/cache-and-coherence.md#持久缓存的文件)。

| `ExecutorBootstrap` 字段 | 类型 | 含义 |
|---|---|---|
| `minimum_capacity` | `uint64` | 已承诺的最小 guest 窗口容量 |
| `protocol_file_offset` | `uint64` | 单一连续协议区（`ProtocolBytes = 0x80B000`）在引导 `memoryFile` 中的偏移 |
| `memory_file_id` | `int32` | Sentry 的引导 MemoryFile FD 数字，作为源关联键 |
| `memory_descriptor_id` | `uint64` | 本次引导资源编号（建立序号 0 的引导关联） |
| `deep_sleep_ticks` | `uint64` | 执行端亲和自旋深睡阈值（单核为 0） |
| `maximum_threads` | `uint32` | 执行线程上限（`1..=128`，线程编号 `0..maximum_threads-1`） |
| `hwcap1` | `uint64` | 既有宿主指令能力位 |
| `thread_priority` | `int32` | 原生执行线程的初始宿主优先级（校验范围 `-20..=20`，基准 nice 为 `base_nice = min(thread_priority, 19)`；后续仅允许经 `setProcessPriority` 正向降权至 `[base_nice, 19]`） |

| `ExecutorReady` 字段 | 类型 | 含义 |
|---|---|---|
| `capacity` | `uint64` | 原生窗口容量 |
| `pid` | `int32` | Executor PID |
| `syscall_tid` | `int32` | syscall 辅助线程 TID |

- **连接与 FD 交接**：Go 经 `SentryHostProxy.SpawnExecutor` 取得并保留 `EmployeeRef` 重要绑定，经 `SpawnedExecutor.TakeBinder` 一次性接管 `+1` `AIBinder*` 构造 `BpExecutor`，并挂接 `AIBinder_linkToDeath`（进程级单例 `DeathRecipient` + 64 位整数令牌表，避免 API 29 缺 `setOnUnlinked` 的回调悬垂）。`IExecutor.attach` 借用 `memory`/`kill` FD（调用侧零 `dup`），服务端 `BnExecutor` 经 `cxx.rs` 以 `dup_borrowed`（`F_DUPFD_CLOEXEC`）复制独立 `OwnedFd` 后初始化地址空间与 `a64-syscall` 线程，并打开 `/proc/self/{fd,limits}` 经 `ExecutorAttachResult` 传回 Sentry（回包析构即释放本地副本）；Sentry 接管后立即执行同步初始采样，任何失败路径均确定性关闭全部 FD。
- **失败收尾**：`attach` 完成前（终止 pipe 尚未武装）走 `Abort` 先调 `EmployeeHost.stop` 再等原 `EmployeeControl` Binder 死亡；`attach` 成功后若解析、校验或初始采样失败，关闭终止 pipe 与 procfs FD 并经 `Detach` 等待原 Binder 死亡。跨语言结构取舍见[原生绑定边界](native-bindings.md)。

| 关键实现文件 | 职责 |
|---|---|
| `contracts/proto/asl/hosted/executor.proto` | 唯一 PB schema（`ExecutorBootstrap`/`ExecutorReady`/`FilesUpdate`，Go 在输出树生成，Rust 由 `shim/build.rs` 生成到 `OUT_DIR`） |
| `contracts/aidl/executor/aidl/com/github/asl/abi/executor/{IExecutor,ExecutorAttachResult}.aidl` | 唯一 NDK Binder 契约（`aidl --lang=ndk --min_sdk_version=29` 生成 C++ `Bp`/`Bn` 绑定） |
| `contracts/abi/go/hosted/wire.go`、`runtime/core/go/sentry/pkg/sentry/platform/asl/address_space.go`、`tools/hosted-abi/main.go` | 定义单一共享协议区布局、导出常量给 Rust、构造 `ExecutorBootstrap` 并在 `reclaimFiles()` 锁外驱动 procfs 压力采样 |
| `runtime/core/go/sentry/pkg/hosted/host/{host.go,pressure_android_arm64.go,binder_android_arm64.go,binder_bridge_android_arm64.cc}` | 接管 `AIBinder*`、挂接死亡令牌表（`DeathState + eventfd`）、经 `lseek(0) + getdents64/read` 采样执行端 FD 压力，并直连发起 `attach`/`createThread`/`filesUpdated`/`setProcessName`/`setProcessPriority` |
| `runtime/core/rust/src/bootstrap.rs`、`src/runtime/hosted/{binder.rs,executor_binder.hpp,executor_binder.cc}` | 编译期核对 Go ABI 布局、经 `cxx.rs` 对接 `BnExecutor`、在 `attach` 时移交 `/proc/self/{fd,limits}` 并经 UniFFI 导出 `create_executor_binder` |

---

## NDK Binder 控制与 procfs 压力采样

单向 `IExecutor` NDK Binder 端点承载全部控制调用；同一 Sentry 内借出/归还不重新 `attach`，资源压力采样不会自行删除 Sentry 仍认为存在的 FD 关联。

```mermaid
flowchart TB
    S["Sentry（Go / cgo BpExecutor + procfs pressureScanner）"]
    E["executor（Rust / cxx BnExecutor）"]
    S -->|"IExecutor.attach（交接 memory / kill）<br/>IExecutor.createThread（创建并启动执行线程）<br/>IExecutor.filesUpdated（导入 / 关联 / 退役）<br/>oneway IExecutor.setProcessName（同步进程名）<br/>oneway IExecutor.setProcessPriority（同步正向降权 nice）"| E
    E -->|"attach 返回 ExecutorReady + /proc/self/{fd,limits} FD<br/>createThread 返回已武装执行线程 TID<br/>filesUpdated 返回 applied_revision"| S
```

| 方向 | AIDL 接口 / 方法 | 传输语义 |
|---|---|---|
| Sentry → 执行端 | `IExecutor.attach(byte[] config, ParcelFileDescriptor memoryFile, ParcelFileDescriptor kill)` | 同步返回 `ExecutorAttachResult`（`ExecutorReady` 与 `/proc/self/{fd,limits}` 只读 FD） |
| Sentry → 执行端 | `IExecutor.createThread(long threadId, ParcelFileDescriptor interrupt)` | 同步创建并启动 `a64-exec-*` 线程（完成信号 pipe 绑定、优先级与 seccomp 安装后返回内核 TID） |
| Sentry → 执行端 | `IExecutor.filesUpdated(byte[] update, ParcelFileDescriptor[] fds)` | 同步返回 `applied_revision`（详见[下文参数与顺序](#filesupdated-参数与顺序)） |
| Sentry → 执行端 | `oneway IExecutor.setProcessName(byte[] name)` | 单向 FIFO 保序，零回复等待 |
| Sentry → 执行端 | `oneway IExecutor.setProcessPriority(int nice)` | 单向 FIFO 保序，零回复等待；严格只降不升（`[base_nice, 19]`） |

### `SetProcessName`

Sentry → executor，`oneway IExecutor.setProcessName(byte[] name)`（最多 15 字节 Linux `comm`，不含 NUL，允许非 UTF-8）。Sentry 发送前校验长度与 NUL；Rust 服务端在 Binder 线程池直接写本进程线程组 leader 的 `comm` 与原始 argv 区，不经过 JVM，不改辅助线程名或 FD 表。

Sentry 仅在 task 创建/恢复、exec 成功、代表进程改名/离开及实际归还 idle 时更新名称；每个地址空间只保留最新待发布名称，由回收协程串行发送，不持 task、池或映射锁等待 RPC。调用错误只记日志，不影响控制连接或 guest syscall 结果。

### `SetProcessPriority`

Sentry → executor，`oneway IExecutor.setProcessPriority(int nice)`，用于把客体进程的正向降权（`nice > 0`、`SCHED_BATCH`、`SCHED_IDLE`）同步到该地址空间对应的 `a64-exec-*` 执行线程。`platform/asl` 在多个共享同一地址空间的活跃线程组之间取最小降权偏移，最终下发 `min(19, baseNice + demotionNice)` 并经回收协程合批串行发送（默认 `demotionNice == 0` 时零 RPC）；空闲归池时重置为 `baseNice`。Rust 服务端校验目标值落在 `[base_nice, 19]` 内（越界拒绝并记日志），在持有 `threads` 锁期间先更新原子 `current_nice`（确保并发新线程直接继承）再对全部存活 `a64-exec-*` TID 调用 `setpriority(PRIO_PROCESS, tid, target_nice)`（忽略 `ESRCH`，`EPERM`/`EACCES` 记告警不终止执行端）。

### procfs FD 压力采样

- **零常驻开销的 FD 交付**：执行端在 `IExecutor.attach` 阶段打开 `/proc/self/fd`（`O_RDONLY | O_DIRECTORY | O_CLOEXEC`）与 `/proc/self/limits`（`O_RDONLY | O_CLOEXEC`），通过 `ExecutorAttachResult` 移交给 Sentry 后立即关闭本地副本（零常驻 FD 与监测线程）。两份 FD 直接绑定内核 `struct pid`，天然免疫 PID 复用，并在 `hidepid=2` 与 non-debuggable release 下无需跨进程打开 `/proc/<pid>` 或调 `prlimit64`。
- **Sentry 侧本地扫描**：`Host.Attach` 完成首次同步采样初始化预算，此后在每执行端 `reclaimFiles()` 协程内按非阻塞定时器扫描：`lseek(0, SEEK_SET) + getdents64` 清点实际打开 FD 数，`lseek(0, SEEK_SET) + read` 刷新 `seq_file` 读取 `Max open files` 软上限（截到 `INT32_MAX`，保留余量 64），产出 `host.Snapshot{SoftLimit, OpenCount}`。即使执行端触及 `EMFILE` 或软上限降为 0，Sentry 仍可持续扫描并下发纯退役 `filesUpdated` 促其恢复。

#### 压力检测、合并、退出语义与锁顺序

`FilesUpdated` 实际导入或退役描述符后非阻塞唤醒 `reclaimFiles()` 重置压力定时器；ART、Binder、SQLite 等外部 FD 活动由自适应定时器补足。所有 `lseek`/`getdents64`/`read` 扫描严格在 `mappingMu` 锁外执行，且仅在满足显著变化门槛时才加锁应用预算并触发退役。

| 压力档位 | 进入条件（空余 FD 数） | 恢复门槛 | 本地采样间隔 |
|---|---|---|---|
| 紧急 | ≤ 保留余量（64） | ≥ 2 倍余量 | 50 ms |
| 紧张 | ≤ `max(2 倍余量, 软上限 / 8)` | ≥ `max(4 倍余量, 软上限 / 4)` | 250 ms |
| 正常 | 超过上述门槛 | — | 活动后 250 ms；稳定时倍增退避至 30 s |

已知事件在 50 ms 窗口内合并，扫描墙钟耗时额外施加 32 倍最小重采样间隔。软上限变化、跨档位、紧急状态收紧或空余数相对上次变化达到 `max(16, 上次空余数 / 8)` 时才更新预算。执行端退出期间（僵尸态 `/proc/self/limits` 返回 0 字节，已回收后 `getdents64` 返回 `ENOENT`、`read` 返回 `ESRCH`），扫描器仅跳过预算更新并退避，不触发 `Revoke()` 也不判定死亡——`AIBinder_linkToDeath` 保持为唯一死亡感知来源。

```mermaid
sequenceDiagram
    participant M as Sentry 映射线程
    participant E as 执行端文件表 (BnExecutor)
    participant C as Sentry 回收协程 (reclaimFiles)
    participant K as 内核 procfs (/proc/exec/{fd,limits})
    M->>E: IExecutor.filesUpdated（持原映射锁）
    E->>E: 原子提交并释放表锁
    E-->>M: applied_revision
    M--)C: pressureWake（非阻塞重置 50 ms 合批定时器）
    C->>K: 锁外 lseek(0)+getdents64 / lseek(0)+read
    K-->>C: 最新 open_count 与 soft_limit
    C->>C: 显著变化时取得原映射锁、应用最新预算
    C->>E: 必要的 filesUpdated 退役批次
```

远端进程死亡由 `AIBinder_linkToDeath` 驱动 `Done()` 立即唤醒等待路径，但并不替代最终退役的完整死亡确认；最终退役先关闭终止 pipe、取消在途等待并释放 `AIBinder*`，再等待[原 Employee Binder 死亡](../process/lifecycle.md#最终退役)，随后回收共享分配与长期文件引用。持久缓存不导出控制方法，也不与映射关联共用状态。

---

## 映射文件协议与闲置缓存

Sentry 与 executor 位于不同进程，FD 数字只在当前进程有意义。映射文件前，Sentry 经 `FilesUpdated` 先交付实际文件引用，再经 `MappingChannel` 发 `mmap` 命令引用它，并在映射结束后基于自适应模型保留少量已交付 FD，避免重复传递。

```mermaid
flowchart TB
    Data["原 MapFile 输入<br/>File 对象 / DataFD / 映射权限"] --> S["Sentry hosted<br/>FileKey → 已交付资源"]
    S -->|"首次 / 能力升级"| Update["FilesUpdated + 必要 FD"]
    Update --> E["executor<br/>source_fd → descriptor_id → FD 引用"]
    S -->|"已确认且能力足够"| M["原 mmap 消息 / futex"]
    M --> E
    E --> Native["本地查表 / 宿主 mmap"]
```

| 概念 | 含义与边界 |
|---|---|
| `FileKey` | Sentry 内的 `(memmap.File 对象, DataFD 数字)`（`files.fileKey`）；持有 Go 对象引用防止身份复用，**不保证源 FD 仍打开**，不跨进程传指针 |
| `source_fd` | 原 `DataFD` 数字，保留原 `mmap` 参数；不能单独作为永久身份 |
| `descriptor_id` | 已交付 FD 引用的单调编号，不复用，不代表每次宿主 `open`/`dup3` 版本 |
| `access_mode` | 冷路径对固定 FD 调一次 `F_GETFL` 得到的访问模式，仅在 Sentry 内使用（打开描述的访问模式不可被 `F_SETFL` 改写，实际映射仍由宿主内核检查权限与 seal） |
| 底层内容身份 | 普通文件按 dev/inode 与偏移做 DBT 别名关联；不用于合并不同打开描述的 FD |

### 复用为什么成立与边界

[上游 `AddressSpace.MapFile` 约定](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/platform/platform.go#L365)要求调用方在映射期间持续持有页引用，`DataFD` 就绪等待原样保留。同 `FileKey` 下：
- **访问能力足够**：直接发原 `mmap` 消息，无 `dup`、`F_GETFL`、`fstat` 或 FD RPC；
- **只读引用遇可写映射**（参照[上游 Gofer 共享句柄升级](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/fsimpl/gofer/gofer.go#L2194)）：冷路径重新固定当前 FD，升级后交付新引用并确认；若当前 FD 仍不可写，直接让实际 `mmap` 返回真实 errno；
- **FD 复用或不同数字**：新 `File` 对象或新数字形成新 `FileKey`，先替换关联，不误用旧 FD；写内容、扩容、打洞或换偏移共用同一底层文件，无 FD 更新。

成立边界：
- 当前 decorfs 装配未启用 `overlayfs_stale_read`，沿用上游默认文件一致性假设；
- 活连接不跨 checkpoint/restore 存续，恢复后的地址空间由新 executor 经本协议重新取得映射 FD，见 [checkpoint 与 restore](../kernel/checkpoint.md)；
- executor 固定映射前检查文件块大小：仅当块大小超过宿主页时才调用 `fstatfs` 识别并拒绝 hugetlbfs（防止映射越出预留区间），普通页大小的 AppFuse 文件即使未实现 `FUSE_STATFS` 也可直接映射。

### `FilesUpdated` 参数与顺序

| 输入参数 | 类型 | 含义 |
|---|---|---|
| `base_revision` / `revision` | `uint64` | 上次确认序号 / 应用本批后的新序号 |
| `descriptors` | `DescriptorImport[]` | 首次导入的 FD 引用（`id: uint64`、`fd_index: uint32`、`kind: DescriptorKind`，区分普通文件与 `DESCRIPTOR_KIND_EXECUTION_IMAGE`） |
| `upsert` | `SourceBinding[]` | 新增或更换关联（`source_fd: uint64` → `descriptor_id: uint64`） |
| `removed` / `retired` | `uint64[]` | 删除关联的 `source_fd` / 退役的 `descriptor_id`（不撤销已有映射） |
| `fds` | `ParcelFileDescriptor[]` | 实际交付 FD（发送侧零 `dup` 借用，服务端 `dup_borrowed` 接管）；每批最多 64 个，不限制活跃资源总数 |

返回值 `applied_revision: uint64`。接收端先准备所有 FD 与内容身份再原子提交；重复批次关闭重复 FD，缺口或格式错误保留原状态；关联不得指向缺失或本批退役的资源。仅本批包含退役时才遍历检查现有关联，纯导入跳过。FD 更新与相关 `mmap` 经原 `mappingMu` 串行化，不持目录锁等待 RPC。

```mermaid
sequenceDiagram
    participant S as Sentry hosted
    participant E as executor
    S->>E: 原 attach + 引导关联（序号 0）
    S->>S: 原 DataFD 就绪等待 + mappingMu 内查 FileKey / 访问能力
    opt 首次或能力不足且获得新引用
        S->>S: dup 当前 FD + 一次 F_GETFL
        S->>E: FilesUpdated
        E-->>S: applied_revision
    end
    S->>E: 原 mmap 消息 / 原 futex
    E->>E: 本地查表 / 实际 mmap
    E-->>S: 原回复 / 真实 errno
    S->>S: 仅成功后更新资源使用量
```

### 引用跟踪与自适应闲置缓存

```mermaid
flowchart TB
    Reply["mmap / munmap 成功回复"] --> Track["hosted 私有区间索引<br/>映射范围 → descriptor_id"]
    Track --> Used{"仍有映射 / 在途请求？"}
    Used -->|有| Keep["保留引用"]
    Used -->|无| Idle["闲置引用集合<br/>自适应容量与策略（LRU / LIRS）"]
    Usage["executor host.Snapshot 余量"] --> Budget["资源上限"]
    Budget --> Idle
    Idle --> Pending["超预算 / 已被替代<br/>登记待退役 ID"]
    Pending --> Batch["FilesUpdated 合批确认<br/>数量 / 年龄 / Release / 压力触发"]
    Batch --> Last{"最后一个 Arc 引用？"}
    Last -->|是| Close["关闭 FD"]
    Last -->|否| Wait["等待映射或 DBT 读取者释放"]
```

- **区间跟踪**：hosted 私有区间索引（`google/btree`，`O(log N + 受影响区间数)`）只记录成功的映射与使用量；`MAP_FIXED`、部分 `unmap`、匿名覆盖按受影响区间更新，失败不变。活跃、在途与引导引用不参与淘汰。Sentry 管理身份与确认状态，实际 FD 只由 executor 的 `OwnedFd`/`Arc` 持有；退役仅从资源表移除引用，底层文件若仍被映射或 DBT 持有则延迟至最后引用释放时关闭。
- **自适应预算与策略**：初始目标 64 份闲置引用，真实上限取自 [procfs FD 压力采样](#procfs-fd-压力采样)（`host.Snapshot`）：

$$\text{limit} = \max(0,\; \text{current\_idle} + \text{fd\_soft\_limit} - \text{open\_fd\_count} - \text{fd\_reserve})$$

  实际闲置顺序由 `simplelru` 维护；模型层在固定 LRU 与 LIRS 之间切换，影子模型以倍数容量展开至资源上限（每候选最多 256 个采样驻留键与同规模非驻留历史，参考[多候选模型研究](https://www.usenix.org/conference/atc17/technical-sessions/presentation/waldspurger)），配合 8192 长度的有界 64 位统计指纹历史（不持有已退役 Go `File` 对象）。每 64 个请求复核一次，收益相近且命中覆盖 ≥ 90% 才允许主动缩容；硬压力立即下调上限最低至 0，退役索引按最老优先淘汰。
- **批量退役触发**：闲置淘汰先登记待退役 ID，随下一次必要导入合并发送，或在待退役数达 `min(64, max(1, 目标容量 / 8))`、最老候选满 100 ms、压力上限下调时由回收协程发独立批次；同 `source_fd` 升级不放入 `removed`，冻结前再次借出则取消待退役。`Release` 时只确认已登记的待退役资源，其余闲置引用随空闲 executor 保留。

映射只有这一条交付路径（无逐 `mmap` 单次 FD 交付或逐映射 `fstat`），实现局限在 `platform/asl` 接入与执行端，不改动 gVisor 公共接口或 decorfs（见 [asl 执行平台](../kernel/asl-platform.md#规则)）。

---

## 执行端信号 pipe

Sentry 通过非阻塞 pipe 触发 Linux 向原执行线程或进程发信号。发送只需一次 `write`，不等待 Binder 回复；内核 `F_SETOWN_EX` 保存 `struct pid` 引用，线程或进程退出后旧 pipe 不会误发给复用同一 PID/TID 的新对象。

```mermaid
sequenceDiagram
    participant S as Sentry
    participant B as NDK Binder (IExecutor)
    participant E as executor 原生线程
    participant K as Linux
    S->>S: pipe2(O_NONBLOCK | O_CLOEXEC)
    S->>B: createThread(threadId, pipe 读端)
    B->>E: 移交读端 FD（dup_borrowed）
    E->>K: F_SETOWN_EX(F_OWNER_TID, 自身 TID) + F_SETSIG(SIGCHLD) + O_ASYNC
    E-->>S: TID（已完成信号登记与 seccomp 安装并进入调度循环）
    S->>S: 置 ContextSlot.Interrupt = 1，读取 OwnerTID
    S->>K: write(pipe 写端, 1 字节)
    K->>E: SIGCHLD
    E->>E: 排空 pipe，设置原有 pending 标记
```

| 端点 | 建立时机与接收者 | 信号 | 释放 |
|---|---|---|---|
| 执行线程中断 | 每次 `createThread` 交付读端，新 `a64-exec` 线程绑定自身（`F_OWNER_TID`） | `SIGCHLD` | 原生线程退出时释放读端；Sentry 地址空间回收时释放写端 |
| 强制终止 | `attach` 交付读端，执行端绑定自身进程（`F_OWNER_PID`） | `SIGKILL`，终结整个 executor 进程 | 执行端对象回收时释放读端（`stop` 不提前关闭）；Sentry 地址空间回收时释放写端 |

- **身份与所有权**：绑定发生在目标线程/进程自身，不存在“先取 PID/TID 再绑定”的窗口；终止端点不随辅助线程退出，保证执行线程卡死时仍可强制终结进程。启动失败不发布 TID、不降级数字 `tgkill`。地址空间最终退役先关闭终止端点，再经[原 Employee Binder 死亡确认](../process/lifecycle.md#最终退役)完成回收；空闲借出/归还保留全部端点。
- **合并与错误处理**：pipe 容量交付前设为 4096 字节（按页取整），接收线程登记时一次性分配同容量缓冲；`SIGCHLD` handler 做一次覆盖容量的非阻塞 `read`（`EINTR` 重试）排空 pipe 后置 pending 标记，不分配内存。写端 `EAGAIN` 按已合并成功处理，`EPIPE` 映射为上游 `ESRCH`；关闭 `SIGKILL` pipe 写端会经 `POLL_HUP` 触发 `SIGKILL`，仅用于最终退役或失败路径。Sentry 用读写锁保护写入与关闭，防止并发关闭后 FD 编号复用误写。
