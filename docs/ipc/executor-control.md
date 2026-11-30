# 执行端 D-Bus 控制

[文档目录](../README.md) · [映射文件参数](mapping-files.md) · [术语表](../guide/glossary.md)

同一条预连接 D-Bus P2P 连接承载双向控制：Sentry 通过 ExecutorControl 的 FilesUpdated 交付映射资源、SetProcessName 更新宿主进程名，执行端反向调用 FdSnapshot 通知进程资源压力。中断和强制终止使用[执行端信号 pipe](executor-signals.md)。

```mermaid
flowchart LR
    S["Sentry · Go"] -->|"ExecutorControl.FilesUpdated<br/>导入 / 关联 / 退役"| E["executor · 执行端"]
    S -->|"ExecutorControl.SetProcessName<br/>进程名"| E
    E -->|"SentryControl.FdSnapshot<br/>初始快照 / 显著压力变化"| S
    S -->|"成功收件回复"| E
    E -->|"确认文件更新序号"| S
```

| 方向 | 对象路径 | 接口 / 方法 |
|---|---|---|
| Sentry → 执行端 | `/com/github/rosetta/Executor` | `com.github.rosetta.ExecutorControl.FilesUpdated` |
| Sentry → 执行端 | `/com/github/rosetta/Executor` | `com.github.rosetta.ExecutorControl.SetProcessName` |
| 执行端 → Sentry | `/com/github/rosetta/Sentry` | `com.github.rosetta.SentryControl.FdSnapshot` |

两端复用原 Unix socketpair、EXTERNAL 认证与 UNIX_FD 协商，不依赖总线 daemon。接口生命周期与原控制连接一致，同一 Sentry 内借出/归还不重新 attach。资源压力反馈不会自行删除 Sentry 仍认为存在的 FD 关联。

## FilesUpdated

原子应用源 FD 关联增删与打开描述导入/退役；参数、顺序与引用回收见[映射文件](mapping-files.md#filesupdated-参数)。

## SetProcessName

Sentry → executor，原生签名 `ay → 空回复`。输入为最多 15 字节的 Linux comm，不含 NUL；允许非 UTF-8。Rust 控制服务通过 UniFFI 外部 trait 调用同进程的 Kotlin ProcessTitle，更新线程组 leader 的 comm 与 argv[0]。不改宿主辅助线程名、FD 表或共享协议。

Sentry 仅在 task 创建/恢复、exec 成功、代表进程改名/离开及实际归还 idle 时更新名称。每个地址空间只保留最新待发布名称，原回收协程串行发送；不持 task、池或映射锁等待 RPC。方法错误记日志，不撤销文件控制连接或改变 guest syscall 的结果。原连接死亡仍走既有回收链。名称是异步诊断信息，快速复用时可合并中间变化。

## FdSnapshot

执行端主动调用，D-Bus 原生签名为 `uuu → 空回复`。三个 `UINT32` 输入依次为软上限、实际打开数和保留余量。普通成功回复仅确认快照已收件；预算应用及资源退役由原映射回收协程执行。

| 字段 | 含义 |
|---|---|
| fd_soft_limit | 当前进程 RLIMIT_NOFILE 软上限，按 FD 整数域截到 INT32_MAX；支持合法的 0 软上限 |
| open_fd_count | `/proc/self/fd` 的实际打开数，包括监测器长期持有的目录 FD；降低软上限后允许超过软上限 |
| fd_reserve | 执行端声明的交付与其他原生打开操作余量，当前为 64；Sentry 使用消息中的值 |

Sentry 在认证前注册接收端。连接就绪后，执行端首先推送快照；Sentry 等待该推送初始化预算。此后只在显著变化时通知，Sentry 不定时查询。D-Bus 负责类型检查及请求与回复匹配。上限或数量超出 INT32_MAX、保留余量为 0 或超出 INT32_MAX 时拒绝收件；方法失败、通知超时或连接关闭沿现有失败路径终止原连接，不原地重连或猜测状态。通知不携带或转移 FD。

### 压力检测与合并

监测在现有 a64-control 生命周期内运行，不创建额外 Worker 或同步回调链。a64-control 线程以 `zruntime::block_on` 驱动 zbus 连接、定时器和监测器，执行端不为控制面另起反应器或执行器线程。已提交的 FD 导入/退役唤醒监测器；ART、Binder、SQLite 等外部 FD 活动由进程内自适应采样补足。采样器预先持有一个 CLOEXEC 目录 FD，使用原地 rewind/getdents，后续采样不再申请 FD，因此达到 EMFILE 或软上限降为 0 时仍可报告。

| 压力档位 | 进入条件，以空余 FD 数计 | 恢复门槛 | 本地采样间隔 |
|---|---|---|---|
| 紧急 | ≤保留余量 | ≥2 倍余量 | 50ms |
| 紧张 | ≤max(2 倍余量，软上限/8) | ≥max(4 倍余量，软上限/4) | 250ms |
| 正常 | 超过上述门槛 | — | 活动后 250ms；稳定时倍增退避至 30s |

已知事件合并在 50ms 窗口内；目录扫描的墙钟耗时还会施加 32 倍的最小重采样间隔，限制大 FD 表或连续事件的检测开销。软上限变化、跨压力档位、紧急状态进一步收紧，或空余数相对上次通知变化达到 `max(16, 上次空余数/8)` 时才发布。滞后区间防止临界点来回震荡。正常稳定状态的退避不是实时保证，实际检测还受扫描节流、调度和通知往返影响。

进程内事件只设置一个待检测标记；通知在途时继续合并事件。发送方同一时刻最多一个反向调用，收到普通成功回复后才发送下一次通知。接收方只有一份最新快照和一个唤醒标记，后到快照覆盖尚未应用的旧快照，队列不随变化次数增长。

### 锁顺序与结束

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

通知可以与文件更新并行到达。原生文件更新处理器不等待反向调用；监测器不持文件表锁等待收件确认；Sentry 接收端不获取 syscallThreadMu、不发送 FilesUpdated，也不等待预算应用。原生事件锁内不唤醒或销毁任务 Waker。由这些锁边界避免双向调用互等。

接收端在回复前刷新写超时，避免长时间闲置后沿用旧 FilesUpdated 的过期截止时间。采样、通知和等待均随原连接结束取消；监测器释放其目录 FD，原资源回收与死亡确认顺序不变。

## 生命周期与边界

控制连接关闭使 subprocess 不可继续执行，并唤醒原等待路径；它不确认原生线程已经停止。最终退役先撤销终止 pipe，再等待[原 Worker Binder 死亡](../workers/executor-pool.md#最终退役)，随后回收共享分配与长期文件引用。同步帧和临时 FD 按调用所有权释放。不做活进程原地重连。

使用上游公开 godbus/zbus API，不 fork 库；systrap 边界见 [systrap 规则](../gvisor/systrap.md#规则)。持久缓存不导出控制方法、不传内容 FD，也不与映射关联共用状态。
