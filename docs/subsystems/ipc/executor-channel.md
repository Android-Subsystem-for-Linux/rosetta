# Executor 引导、控制与信号通道

[文档目录](../../README.md) · [Binder 协议](binder.md) · [映射文件协议](mapping-files.md) · [systrap 接缝](../kernel/systrap.md) · [术语表](../../guide/glossary.md)

Sentry 与 executor 位于不同 Android 进程，两者之间有三条分工明确的专用通道：

1. **Binder 引导与线程创建**：一次性交付 `ExecutorBootstrap` / `ExecutorReady` 与三条原生通道 FD，后续只承载 `createThread` / `startThread`。
2. **预连接 D-Bus P2P 控制通道**：承载映射 FD 同步（`FilesUpdated`）、宿主进程名更新（`SetProcessName`）与反向 FD 资源压力通知（`FdSnapshot`）。
3. **非阻塞内核信号 pipe**：承载执行线程中断（`SIGCHLD`）与整进程强制终止（`SIGKILL`），内核直接绑定原线程/进程 `struct pid`，不经过 Binder 或 D-Bus 往返。

guest syscall 与上下文切换热路径仍走原 systrap 共享内存与 futex，不经过上述三条通道。

---

## 引导消息与就绪握手

**引导配置和就绪结果各只有一份 proto 定义。Go 与 Rust 直接使用生成类型，没有手写字段镜像，也不再经 Kotlin 编解码。FD 与 Binder 代理随 NDK Binder 事务直传。**

```mermaid
flowchart TB
    Schema["顶层 proto<br/>contracts/proto/rosetta/hosted/executor.proto"] --> Go["Go 生成类型"]
    Schema --> Rust["prost 生成类型"]
    Go -->|"一次 PB 编码 + 借用 FD<br/>cgo + AIDL NDK BpExecutor"| Engine["cxx.rs + AIDL NDK BnExecutor<br/>dup_borrowed 接管 OwnedFd"]
    Rust -.-> Engine
```

唯一 schema 为 `contracts/proto/rosetta/hosted/executor.proto`（package `rosetta.hosted`）。`ExecutorBootstrap` 只携带单次附着的运行时参数，不包含 Android 组件、槽位或执行端选定的实际基址；静态 stub 逻辑布局与上游 systrap 常量由 `tools/hosted-abi` 在编译期从 Go 源码直接生成给 Rust。

| `ExecutorBootstrap` 字段 | Protobuf 类型 | 含义 |
|---|---|---|
| `minimum_capacity` | `uint64` | 已承诺的最小 guest 窗口容量 |
| `syscall_file_offset` | `uint64` | 原 syscall 共享页的文件偏移 |
| `syscall_sysmsg_id` | `uint32` | 分配给 syscall 线程的 sysmsg 槽号（与 `createThread`/`startThread` 同域） |
| `memory_file_id` | `int32` | Sentry 的引导 MemoryFile FD 数字，作为源关联键 |
| `memory_descriptor_id` | `uint64` | 本次引导资源编号 |
| `deep_sleep_ticks` | `uint64` | 原 systrap 深睡阈值 |
| `maximum_threads` | `uint32` | 原生线程总数，包含 syscall 线程 |
| `hwcap1` | `uint64` | 既有宿主指令能力位 |
| `thread_priority` | `int32` | 原生执行线程的宿主 nice：沿用上游 systrap 初始化线程 nice+1 的规则，执行端在线程出生时设置；guest 的 nice 由虚拟内核维护 |

| `ExecutorReady` 字段 | Protobuf 类型 | 含义 |
|---|---|---|
| `capacity` | `uint64` | 原生窗口容量 |
| `pid` | `int32` | Executor PID |
| `syscall_tid` | `int32` | syscall 辅助线程 TID |

| 边界 | 输入 / 返回 |
|---|---|
| Go → Kotlin `SpawnExecutorAsync` | 请求 `nativeThreads` 规格的 executor Worker；Kotlin 建立 `SentryChildBindings.retainExecutor` 重要绑定并保留 `WorkerRef`，返回 `SpawnedExecutor` |
| Kotlin → Go `SpawnedExecutor.TakeBinder` | 一次性将 `SpawnedWorker.endpoint`（`ExecutorRole.endpoint` 的 `IExecutor` Binder）经 JNA `NdkBinderInterop.fromJavaBinder`（直调 `libbinder_ndk.so` `AIBinder_fromJavaBinder`，零自定义 JNI 导出）转为 `+1` 强引用 `AIBinder*` 裸指针移交 Go 独占所有权 |
| NDK Binder `IExecutor.attach` | Go cgo 客户端经 `aidl --lang=ndk` 生成的 `BpExecutor` 直发 `ExecutorBootstrap` PB bytes + `BorrowedScopedFd` 借用 `memory/control/kill` FD（调用侧零 `dup`）；服务端 `BnExecutor` 经 `cxx.rs` 桥接进入 Rust，对 `ScopedFileDescriptor` 执行 `dup_borrowed`（`F_DUPFD_CLOEXEC`）接管独立 `OwnedFd`，回复 `ExecutorReady` PB bytes |
| NDK Binder `IExecutor.createThread` / `startThread` | Go cgo 客户端经 `BpExecutor` 直传 `sysmsgId`（`long` 无损承载 `uint32`）与借用 `interrupt` FD；服务端 `BnExecutor` + `cxx.rs` 接管 FD 并返回 `tid` 或空成功状态 |

缓存目录只来自 Kotlin 的 `Context.codeCacheDir`，在 `ExecutorRole` 构造 `endpoint` 时经 UniFFI `createExecutorBinder` 传入 Rust 取得 `+1` `AIBinder*`，再由 JNA `NdkBinderInterop.toJavaBinder`（调用 `libbinder_ndk.so` `AIBinder_toJavaBinder`）翻转为 `IBinder`，不进入 Go 构造的 PB；执行端在其下按 group 建子目录，见[持久缓存与一致性](../execution/cache-and-coherence.md#持久缓存的文件)。缓存身份由源码与编译条件决定，不进入 Worker 出生参数。

PB 仅在实例引导和就绪交接时使用，不进入 mmap、sysmsg 或执行热路径。服务端在 `BnExecutor` 回调内通过 `dup_borrowed`（`fcntl_dupfd_cloexec`）从 `ScopedFileDescriptor` 复制出独立 `FD_CLOEXEC` `OwnedFd` 后再解码和验证；解码失败、重复 attach、无效布局均自动释放全部 FD。`attach` 完成前（`openTransport` 或 `transport.Attach` 失败，终止 pipe 尚未确认武装）走 `AbortAsync` 经 `IWorkerHost.stop` 主动终止并等待原 `IWorker` Binder 死亡；`attach` 成功后若就绪消息解析或后续建链失败，直接关闭终止 pipe 并经 `DetachAsync` 等待原 Binder 死亡。

### 引导实现位置

| 文件 | 职责 |
|---|---|
| `contracts/proto/rosetta/hosted/executor.proto` | 唯一 PB schema；Go 由 `//runtime/core/sentry/api:hosted` 在 Bazel 输出树生成，Rust 由 `runtime/core/shim/build.rs` 经 `prost-build` 生成到 `OUT_DIR` |
| `runtime/core/android/src/main/aidl/.../IExecutor.aidl` | 唯一 Binder 接口契约；由 `aidl_ndk_library`（`aidl --lang=ndk --min_sdk_version=29`）生成 C++ `IExecutor` / `BpExecutor` / `BnExecutor` 供 Go 与 Rust 共用 |
| `runtime/core/sentry/pkg/sentry/platform/systrap/stubhost_arm64.go` | 定义 hosted stub 静态布局常量并构造 `ExecutorBootstrap` |
| `tools/hosted-abi/main.go` | 在编译期从 Go 源码向 Rust 导出上游 systrap 与 hosted stub 布局常量 |
| `runtime/core/sentry/pkg/hosted/host/host.go`、`binder_android_arm64.go`、`binder_bridge_android_arm64.cc` | 经 `SentryHostProxy.SpawnExecutorAsync` 取得并接管 `AIBinder*`，通过生成 `BpExecutor` 直连交付 `ExecutorBootstrap` / `createThread` / `startThread` 并核对 `ExecutorReady` 容量 |
| `runtime/core/android/.../SentryHostBinderAdapter.kt`、`ExecutorRole.kt`、`NdkBinderInterop.kt` | 仅负责 Worker 生命周期绑定、经 UniFFI 调用 `shim` `createExecutorBinder` 及经 JNA 直调 `libbinder_ndk.so` 完成 `IBinder` ↔ `AIBinder*` 端点桥接；零自定义 JNI 导出，不参与 PB 编解码与热路径转发 |
| `runtime/core/shim/src/bootstrap.rs`、`src/runtime/hosted/{binder.rs,executor_binder.hpp,executor_binder.cc}` | 编译期核对 Go ABI 布局、校验运行时引导参数并派生各协议区地址；经 `cxx.rs` 对接生成 `BnExecutor` 服务端并经 UniFFI 导出 `create_executor_binder` |

### 同类结构的取舍

| 结构 | 处理 |
|---|---|
| 引导配置与就绪结果 | 各只有一份生成类型 `ExecutorBootstrap` / `ExecutorReady` |
| `ExecutorUsage` / `ExecRequest` | 使用单源 PB；OCI root/bind 没有挂载批次消息 |
| `StateSnapshot` / `SentryState` / `WorkerInfo` | 分别是 Go 内核运行状态、Sentry 经 Binder 报告的容器状态和 Supervisor 的 Worker 记录；状态需要转换，不是同一消息的镜像 |
| systrap 共享结构与 `FilesUpdated` 参数 | 保持原协议与类型化参数，不改为 PB 字节容器 |
| `WorkerLaunch` 与角色参数 | Kotlin 管理模型；数据库继续 JSON，不因引导消息调整持久化 |

---

## D-Bus 双向控制

同一条预连接 D-Bus P2P 连接承载双向控制：Sentry 通过 `ExecutorControl` 的 `FilesUpdated` 交付映射资源、`SetProcessName` 更新宿主进程名，执行端反向调用 `FdSnapshot` 通知进程资源压力。

```mermaid
flowchart TB
    S["Sentry（Go 控制客户端）"]
    E["executor（Rust zbus 控制服务）"]
    S -->|"ExecutorControl.FilesUpdated（导入 / 关联 / 退役）<br/>ExecutorControl.SetProcessName（同步进程名）"| E
    E -->|"确认 applied_revision"| S
    E -->|"SentryControl.FdSnapshot（初始与压力变化快照）"| S
```

| 方向 | 对象路径 | 接口 / 方法 |
|---|---|---|
| Sentry → 执行端 | `/com/github/rosetta/Executor` | `com.github.rosetta.ExecutorControl.FilesUpdated` |
| Sentry → 执行端 | `/com/github/rosetta/Executor` | `com.github.rosetta.ExecutorControl.SetProcessName` |
| 执行端 → Sentry | `/com/github/rosetta/Sentry` | `com.github.rosetta.SentryControl.FdSnapshot` |

两端复用原 Unix socketpair、EXTERNAL 认证与 `UNIX_FD` 协商，不依赖总线 daemon。接口生命周期与原控制连接一致，同一 Sentry 内借出/归还不重新 attach。资源压力反馈不会自行删除 Sentry 仍认为存在的 FD 关联。

### `FilesUpdated`

原子应用源 FD 关联增删与打开描述导入/退役；参数、顺序与引用回收见[映射文件协议](mapping-files.md#filesupdated-参数与顺序)。

### `SetProcessName`

Sentry → executor，原生签名 `ay → 空回复`。输入为最多 15 字节的 Linux `comm`，不含 NUL；允许非 UTF-8。Rust 控制服务直接写本进程线程组 leader 的 `comm` 与原始 argv 区，不经过 JVM，不改宿主辅助线程名、FD 表或共享协议。

Sentry 仅在 task 创建/恢复、exec 成功、代表进程改名/离开及实际归还 idle 时更新名称。每个地址空间只保留最新待发布名称，原回收协程串行发送；不持 task、池或映射锁等待 RPC。方法错误记日志，不撤销文件控制连接或改变 guest syscall 的结果。原连接死亡仍走既有回收链。名称是异步诊断信息，快速复用时可合并中间变化。

### `FdSnapshot`

执行端主动调用，D-Bus 原生签名为 `uuu → 空回复`。三个 `UINT32` 输入依次为软上限、实际打开数和保留余量。普通成功回复仅确认快照已收件；预算应用及资源退役由原映射回收协程执行。

| 字段 | 含义 |
|---|---|
| `fd_soft_limit` | 当前进程 `RLIMIT_NOFILE` 软上限，按 FD 整数域截到 `INT32_MAX`；支持合法的 0 软上限 |
| `open_fd_count` | `/proc/self/fd` 的实际打开数，包括监测器长期持有的目录 FD；降低软上限后允许超过软上限 |
| `fd_reserve` | 执行端声明的交付与其他原生打开操作余量，当前为 64；Sentry 使用消息中的值 |

Sentry 在认证前注册接收端。连接就绪后，执行端首先推送快照；Sentry 等待该推送初始化预算。此后只在显著变化时通知，Sentry 不定时查询。D-Bus 负责类型检查及请求与回复匹配。上限或数量超出 `INT32_MAX`、保留余量为 0 或超出 `INT32_MAX` 时拒绝收件；方法失败、通知超时或连接关闭沿现有失败路径终止原连接，不原地重连或猜测状态。通知不携带或转移 FD。

#### 压力检测与合并

监测在现有 `a64-control` 生命周期内运行，不创建额外 Worker 或同步回调链。`a64-control` 线程以 `zruntime::block_on` 驱动 zbus 连接、定时器和监测器，执行端不为控制面另起反应器或执行器线程。已提交的 FD 导入/退役唤醒监测器；ART、Binder、SQLite 等外部 FD 活动由进程内自适应采样补足。采样器预先持有一个 `CLOEXEC` 目录 FD，使用原地 rewind/getdents，后续采样不再申请 FD，因此达到 `EMFILE` 或软上限降为 0 时仍可报告。

| 压力档位 | 进入条件（以空余 FD 数计） | 恢复门槛 | 本地采样间隔 |
|---|---|---|---|
| 紧急 | ≤ 保留余量 | ≥ 2 倍余量 | 50 ms |
| 紧张 | ≤ `max(2 倍余量, 软上限 / 8)` | ≥ `max(4 倍余量, 软上限 / 4)` | 250 ms |
| 正常 | 超过上述门槛 | — | 活动后 250 ms；稳定时倍增退避至 30 s |

已知事件合并在 50 ms 窗口内；目录扫描的墙钟耗时还会施加 32 倍的最小重采样间隔，限制大 FD 表或连续事件的检测开销。软上限变化、跨压力档位、紧急状态进一步收紧，或空余数相对上次通知变化达到 `max(16, 上次空余数 / 8)` 时才发布。滞后区间防止临界点来回震荡。正常稳定状态的退避不是实时保证，实际检测还受扫描节流、调度和通知往返影响。

进程内事件只设置一个待检测标记；通知在途时继续合并事件。发送方同一时刻最多一个反向调用，收到普通成功回复后才发送下一次通知。接收方只有一份最新快照和一个唤醒标记，后到快照覆盖尚未应用的旧快照，队列不随变化次数增长。

#### 锁顺序与结束

```mermaid
sequenceDiagram
    participant M as Sentry 映射线程
    participant E as 执行端文件表
    participant P as 执行端监测器
    participant R as Sentry 通知接收端
    participant C as Sentry 回收协程
    M->>E: FilesUpdated（持原映射锁）
    E->>E: 原子提交并释放表锁
    E->>P: 设置待检测标记
    E-->>M: applied_revision
    P->>R: FdSnapshot
    R->>R: 替换最新快照、唤醒
    R-->>P: 空成功回复
    C->>C: 取得原映射锁、应用最新预算
    C->>E: 必要的 FilesUpdated 退役批次
```

通知可以与文件更新并行到达。原生文件更新处理器不等待反向调用；监测器不持文件表锁等待收件确认；Sentry 接收端不获取 `syscallThreadMu`、不发送 `FilesUpdated`，也不等待预算应用。原生事件锁内不唤醒或销毁任务 Waker。由这些锁边界避免双向调用互等。

接收端在回复前刷新写超时，避免长时间闲置后沿用旧 `FilesUpdated` 的过期截止时间。采样、通知和等待均随原连接结束取消；监测器释放其目录 FD，原资源回收与死亡确认顺序不变。

控制连接关闭使 subprocess 不可继续执行并唤醒原等待路径，但不确认原生线程已经停止。最终退役先撤销终止 pipe，再等待[原 Worker Binder 死亡](../workers/executor-pool.md#最终退役)，随后回收共享分配与长期文件引用。使用上游公开 godbus/zbus API，不 fork 库；systrap 边界见 [systrap 规则](../kernel/systrap.md#规则)。持久缓存不导出控制方法、不传内容 FD，也不与映射关联共用状态。

---

## 执行端信号 pipe

Sentry 通过非阻塞 pipe 触发 Linux 向原执行线程发送信号。发送只需一次 `write`，不等待 Binder 或 D-Bus 回复；内核保存原线程身份，线程或进程退出后，旧 pipe 不会向复用同一 PID/TID 的新对象发送信号。

```mermaid
sequenceDiagram
    participant S as Sentry
    participant B as Binder
    participant E as executor 原生线程
    participant K as Linux
    S->>S: pipe2(O_NONBLOCK | O_CLOEXEC)
    S->>B: createThread(sysmsgId, pipe 读端)
    B->>E: 移交读端 FD
    E->>K: F_SETOWN_EX(F_OWNER_TID, 自己的 TID)
    E->>K: F_SETSIG(SIGCHLD) + O_ASYNC
    E-->>S: TID，已完成信号登记与 seccomp 安装
    S->>B: startThread(sysmsgId)
    S->>S: 原版 Context.Interrupt = 1，选择 ThreadID
    S->>K: write(该线程的 pipe 写端, 一个字节)
    K->>E: SIGCHLD
    E->>E: 清空 pipe，设置原有 pending 标记
```

### 端点与所有权

| 端点 | 建立时机与接收者 | 信号 | 释放 |
|---|---|---|---|
| 执行线程中断 | 每次 `createThread` 交付读端，由新 `a64-exec` 线程绑定自己 | `SIGCHLD` | 原生线程退出时释放读端；Sentry 地址空间回收时释放写端 |
| 强制终止 | `attach` 交付读端，由执行端绑定 executor 自身进程（`F_OWNER_PID`） | `SIGKILL`，终结整个 executor 进程 | 执行端对象回收时释放读端，`stop` 不提前关闭；Sentry 地址空间回收时释放写端 |

Sentry 创建 pipe，保留写端；Go 侧通过 `BpExecutor`（`BorrowedScopedFd` 封装裸 FD 并在析构时 `release()`）直接借用读端 FD 写入事务（调用侧不 `dup`、不经过 Kotlin `ParcelFileDescriptor`），Binder 驱动复制到接收进程后，`BnExecutor` 经 `cxx.rs` 将借用句柄传入 Rust，Rust 立刻用 `dup_borrowed`（`F_DUPFD_CLOEXEC`）接管独立 `OwnedFd`。启动失败不发布 TID，不降级为数字 `tgkill` 或远程代发。地址空间最终退役关闭终止端点，再通过[原 Worker Binder 死亡确认](../workers/executor-pool.md#最终退役)完成回收；空闲借出/归还保留端点。

内核的 `F_SETOWN_EX` 保存 `struct pid` 引用，而非在发送时重新按数字查找目标。中断绑定发生在接收线程本身，终止端点绑定当前进程本身，不存在先取得 PID/TID、待对象退出后再绑定到新对象的窗口。终止端点的目标和 FD 均不跟随辅助线程退出，保证执行线程收尾卡住时仍可强制终止整个进程。Supervisor 继续管理启动身份和生命周期，不参与每次中断。

### 中断合并与错误

pipe 容量在交付前设为 4096 字节（内核按页面大小取整），交付后不调整。接收线程在登记时读取实际容量，一次性分配同容量缓冲区。`SIGCHLD` handler 仅执行一次覆盖容量的非阻塞 `read`（`EINTR` 重试），再执行已有的代码同步确认与 pending 标记；不分配内存、不增加辅助转发线程。内核 pipe 锁保证本次 `read` 排空已写入内容，后续 `write` 会再次通知。

`SIGCHLD` 会合并，因此每次收到它都排空 pipe，包括执行端自身发起的缓存同步或停止信号。是否向 guest 报告中断仍由原版 `Context.Interrupt` 决定。消息、寄存器、共享队列、futex、线程选择和映射顺序均保持上游。

写端 `EAGAIN` 表示 pipe 已满、已有待处理通知，按成功合并；`EINTR` 重试。读端关闭时写端 `EPIPE` 映射为上游 `ESRCH`；其他错误保留。写入成功表示提交通知，不承诺 guest 已处理。读端发生非预期错误时执行端终止，沿现有控制连接断开与死亡唤醒路径收尾。

关闭 `SIGKILL` pipe 的写端也会因 `POLL_HUP` 触发 `SIGKILL`，因此关闭该端点表示撤销整个执行端，只用于地址空间退役或失败路径。

同 UID 的信号权限不依赖 ptrace、dumpable 或父子关系。本方案选择 pipe 是为了绑定原内核身份和提供所有者消失时的终止联动；相较直接 `tgkill`，它增加 FD、缓冲区和 handler 排空操作，不将普通算法的性能结果作为信号成本对照。

Sentry 的读锁覆盖写入，关闭端点取得写锁，避免并发关闭后 FD 编号复用而误写其他文件。空闲 executor 保留全部端点，借出/归还不重建或重新绑定。执行端内部针对自己仍登记的线程使用原有 `tgkill`；登记生命周期锁和控制读者计数维持其退出同步。
