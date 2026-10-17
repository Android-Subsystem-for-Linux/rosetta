# ExecutorControl

[文档目录](../README.md) · [映射文件参数](mapping-files.md)

**ExecutorControl 通过预连接 D-Bus 交付映射文件，提供 FilesUpdated 和低频 ResourceUsage。中断和强制终止使用[执行端信号 pipe](executor-signals.md)。DBT 持久缓存由 a64shim 后台直接访问共享 cache.db。**

```mermaid
flowchart LR
    S["Sentry control.Client"] -->|"预连接 D-Bus"| E["ExecutorControl"]
    E --> F["FilesUpdated<br/>同步确认 / 真实 FD 引用"]
    E --> R["ResourceUsage<br/>进程资源余量快照"]
    Cache["a64shim 缓存后台"] --> Disk["App 共享 cache.db BLOB"]
```

| 项 | 契约 |
|---|---|
| 对象路径 | `/com/github/rosetta/Executor` |
| 接口 | `com.github.rosetta.ExecutorControl` |
| 接收方 | Worker/executor 内 a64shim |
| 生命周期 | 与原执行端控制连接一致；同 sentry 借出/归还不重新注册或 attach |

## FilesUpdated

原子应用源 FD 关联增删、打开描述导入/退役；[全部参数](mapping-files.md#filesupdated-参数)。新 FD 按标准 UNIX_FD 交付，已有资源只改关联。完整更新确认后才提交依赖它的原 mmap。

冷路径在 Sentry dup 固定当前借用 FD，持有到确认或失败关闭；executor 用标准 OwnedFd / Arc 管理收到的引用，关联表和现有映射共享引用，不为入表再 dup。重复批次不重复接管 FD，失败释放本批资源，不能留下半批状态。引用回收见[映射文件](mapping-files.md#引用与回收)。

## ResourceUsage

无输入参数，返回 Protobuf 编码的字节数组。单源定义为 [executor.proto](../../proto/src/main/proto/rosetta/hosted/executor.proto) 中的 ExecutorResourceUsage；Go/Rust 使用同源生成类型。

| 字段 | 含义 |
|---|---|
| fd_soft_limit | 当前进程 RLIMIT_NOFILE 软上限，按实际 FD 整数域截到 INT32_MAX；无限上限同样截取 |
| open_fd_count | 遍历 `/proc/self/fd` 得到的实际打开数，扣除遍历自身的目录 FD |
| sampled_monotonic_ns | 遍历完成时 CLOCK_MONOTONIC 纳秒时间 |

连接引导时读取一次，随后现有映射回收协程每秒复核。读取在原映射锁外进行；只读快照不改变 FilesUpdated 序号或关联。ART、Binder 与其他线程可以在采样期间并发打开/关闭 FD，因此快照是容量决策的提示，不能保证之后的宿主操作成功。采样失败、非法返回或控制结果未知沿现有连接失败语义处理。

## 生命周期与边界

控制连接关闭使 subprocess 不可继续执行，并唤醒原等待路径；它不确认原生线程已经停止。最终退役先撤销终止 pipe，再等待[原 Worker Binder 死亡](../workers/executor-pool.md#最终退役)，随后回收共享分配与长期文件引用。同步帧和临时 FD 按调用所有权释放。不引入活进程原地重连、courier、reset/clear/epoch 方法或原共享字段。

使用上游公开 godbus/zbus API，不 fork 库。原 systrap/LISAFS 消息、布局、寄存器和 futex 不变。磁盘缓存不导出控制方法、不传内容 FD、不与映射关联共用状态、队列或回收器，见[缓存架构](../storage/cache/architecture.md)。
