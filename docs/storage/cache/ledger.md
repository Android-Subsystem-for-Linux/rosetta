# 缓存目录同步

[文档目录](../../README.md) · [与映射同步的边界](../../ipc/replication.md) · [完整参数](protocol.md)

**缓存独立使用 Feed 与 Ledger；Ledger 只取全量，CachesUpdated 只应用增量，Load/Store 只处理内容。目录不持有 FD，访问只查本进程内存。**

```mermaid
flowchart TB
    Authority["Sentry：容器缓存目录"] --> Snapshot["同修订共享不可变快照"]
    Snapshot --> Ledger["Ledger 全量回复"]
    Authority --> Feed["缓存 Feed<br/>触及 key 的 before/after 净变化"]
    Feed --> Update["ExecutorControl.CachesUpdated"]
    Ledger --> Local["executor 本地缓存 Ledger"]
    Update --> Local
    Local --> Read["热查询：本地内存<br/>不可用时本地翻译"]
```

## 全量基线

Ledger 无参数，返回 revision、available、全部 group/key/length。修订不变时，Sentry 复用同一不可变行数组；每连接只保存同步进度和触及 key 的变化，不复制完整目录 map。目录变化使快照过期，下一次全量请求再构建，不在每次 Store 上复制全表。

全量捕获与连接基线在同一短锁边界建立；回复实际发送完成后才开放推送。未安装全量的客户端返回 NotReady。新 Ledger 使旧在途确认失效，晚到 ACK 不得推进新基线。全量不能截断；超限保留本地翻译，不由 Load 偷带目录或预开全部 FD。

## 稀疏净变化

每个连接对触及 key 保存“本批开始值、最新值”。开始值由第一次变化前的目录值捕获；后续只改最新值。两者相等时抵消，不依赖完整 baseline map。

| 条件 | 行为 |
|---|---|
| 正常变化 | 冻结完整区间净变化，同 key 一个最终操作 |
| 在途期间又有变化 | 合并到下一批，不修改在途批次 |
| 重复/旧批次 | 不重复应用，回复当前序号 |
| 基线缺口 | 返回 OutOfSync，后台重新 Ledger，查询暂按 miss |
| 未知发送结果 | 重发同一不可变批次 |
| 净变化为空且可用状态未变 | 不发无意义更新；后续完整净变化可跨目录序号发送 |

可用状态、目录增删与序号在本地短锁下一次提交；增量不复制整表。Store Accepted、有效 Remove、淘汰和已确认缺文件产生变化；AlreadyPresent、访问时间、pending 转正式文件不产生目录变化。删除目录项不撤销已取得内容或已准备代码。

## 独立生命周期

缓存保持自己的 Feed、背景驱动、超时、重试与重新 Ledger；不共用映射的同步确认、资源表、回收队列或业务锁。Tgkill/CachesUpdated/FilesUpdated 复用原连接与对象，传输竞争仍须测量。

Ledger/CachesUpdated 期限 5s。目录消息用标准 D-Bus/内存限制，不套用内容的 64 条/1MiB 限制。不得发送半批却推进整个区间序号。

“最新”指已接收的最新连续状态；传播窗口可能暂时 miss，不在访问时查询 Sentry。没有配置 FD、JSON、注册/订阅方法、WorkerLease或新连接。缓存 RPC 职责/参数、DB/磁盘格式不变；增量名为 CachesUpdated，不保留旧名兼容。
