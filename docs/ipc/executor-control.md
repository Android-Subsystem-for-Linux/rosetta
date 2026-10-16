# ExecutorControl

[文档目录](../README.md) · [映射文件参数](mapping-files.md)

**同一原生对象提供 Tgkill、FilesUpdated，使用预连接 D-Bus。DBT 持久缓存由 a64shim 后台直接访问共享 cache.db。**

```mermaid
flowchart LR
    S["Sentry control.Client"] -->|"预连接 D-Bus"| E["ExecutorControl"]
    E --> T["Tgkill<br/>原信号投递"]
    E --> F["FilesUpdated<br/>同步确认 / 真实 FD 引用"]
    Cache["a64shim 缓存后台"] --> Disk["App 共享 cache.db BLOB"]
```

| 项 | 契约 |
|---|---|
| 对象路径 | `/com/github/rosetta/Executor` |
| 接口 | `com.github.rosetta.ExecutorControl` |
| 接收方 | Worker/executor 内 a64shim |
| 生命周期 | 与原执行端控制连接一致；同 sentry 借出/归还不重新注册或 attach |

## Tgkill

Sentry → executor，保留原目标检查、调用参数和 errno。

| 输入 | 类型 | 含义 |
|---|---|---|
| tgid | 有符号32位整数 | 宿主进程ID |
| tid | 有符号32位整数 | 宿主线程ID |
| signo | 有符号32位整数 | 原信号编号 |

返回 errno：有符号32位整数，成功0，失败原错误。SIGKILL 不等待被终结方回复，结果不明不重发。该方法不取得映射关联业务锁。

## FilesUpdated

原子应用源 FD 关联增删、打开描述导入/退役；[全部参数](mapping-files.md#filesupdated-参数)。新 FD 按标准 UNIX_FD 交付，已有资源只改关联。完整更新确认后才提交依赖它的原 mmap。

冷路径在 Sentry dup 固定当前借用 FD，持有到确认或失败关闭；executor 用标准 OwnedFd / Arc 管理收到的引用，关联表和现有映射共享引用，不为入表再 dup。重复批次不重复接管 FD，失败释放本批资源，不能留下半批状态。引用回收见[映射文件](mapping-files.md#引用与回收)。

## 生命周期与边界

控制连接关闭沿原死亡与等待唤醒路径处理；同步帧、临时 FD 和长期映射引用各自释放。不引入活进程原地重连、courier、reset/clear/epoch 方法或原共享字段。

使用上游公开 godbus/zbus API，不 fork 库。原 systrap/LISAFS 消息、布局、寄存器和 futex 不变。磁盘缓存不导出控制方法、不传内容 FD、不与映射关联共用状态、队列或回收器，见[缓存架构](../storage/cache/architecture.md)。
