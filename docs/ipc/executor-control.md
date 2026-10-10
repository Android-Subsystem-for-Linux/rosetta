# ExecutorControl

[文档目录](../README.md) · [同步边界](replication.md) · [映射文件参数](mapping-files.md)

**同一原生对象提供 Tgkill、CachesUpdated、FilesUpdated；复用原有 D-Bus 连接。**

```mermaid
flowchart LR
    S["Sentry control.Client"] -->|"同一预连接D-Bus"| E["ExecutorControl"]
    E --> T["Tgkill：原信号投递"]
    E --> C["CachesUpdated：缓存目录实例"]
    E --> F["FilesUpdated：文件关联/资源实例"]
    C --> CL["缓存 Ledger<br/>后台重试 / 重新拉取"]
    F --> FT["文件表<br/>同步确认 / 真实 FD 引用"]
```

| 项 | 目标 |
|---|---|
| 对象路径 | `/com/github/rosetta/Executor` |
| 接口 | `com.github.rosetta.ExecutorControl` |
| 接收方 | Worker/executor 内 a64shim |
| 生命周期 | 与原执行端控制连接一致；同 sentry 借出/归还不重新注册或 attach |
| Sentry另一端 | 原 Cache 对象接收 Ledger/Load/Store/Remove；不新增万能命令或FD查询对象 |

## Tgkill

Sentry → executor；保留原目标检查、调用参数和 errno。

| 输入 | 类型 | 含义 |
|---|---|---|
| tgid | 有符号32位整数 | 宿主进程ID |
| tid | 有符号32位整数 | 宿主线程ID |
| signo | 有符号32位整数 | 原信号编号 |

返回 errno：有符号32位整数，成功0，失败原错误。SIGKILL 不等待被终结方回复，结果不明不重发。该方法不取得目录或文件业务锁。

## CachesUpdated

只原子应用缓存目录的净变化；[全部参数](../storage/cache/protocol.md#cachesupdated推送账本增量)。初始化或缺口由缓存后台 Ledger 恢复，接收方法不反向 RPC、不访问磁盘、不等待内容后台。

## FilesUpdated

只原子应用源 FD 关联增删、打开描述导入/退役；[全部参数](mapping-files.md#filesupdated-参数)。新 FD 按标准 UNIX_FD 交付，已经存在的资源只改关联，不再传 FD。完整更新确认后才提交依赖它的原 mmap。

## 内部结构与清理

两个更新方法分别维护自己的状态和序号，不使用统一泛型状态机、大锁、万能类型或串行业务队列。各方法用标准 FD 所有权处理接管/失败释放。Tgkill 不等待账本锁；同一连接的实际传输竞争纳入测量。

控制连接关闭沿原死亡/等待唤醒路径处理；同步帧、临时FD和长期映射引用各自释放。不引入活进程原地重连、courier、reset/clear/epoch方法或原共享字段。

新映射路径验证后删除 DeliverMappingFd 与 MappingDelivery 单次槽；保留缓存自己的 Feed/Ledger。使用上游公开 godbus/zbus API，不 fork 库；配置资源仍使用统一 Resources，外部 XML 不手写内联进 Go。原 systrap/LISAFS 消息、布局、寄存器和 futex 不变。
