# 账本全量、增量与本地访问

[文档目录](../../README.md)

**Ledger 只取全量账本；CacheUpdated 只应用增量；Load 只加载缓存内容；Store 只保存内容。目录查询只访问本进程内存，不发 RPC。配置不传文件描述符、不用 JSON。CacheUpdated 并入统一 ExecutorControl，与 Tgkill、DeliverMappingFd 共用一个对象和接口。**

```mermaid
flowchart LR
    S["Sentry：权威目录"] -->|"Tgkill / DeliverMappingFd / CacheUpdated"| E["唯一 ExecutorControl 对象"]
    E -->|"CacheUpdated 应用增量"| C["a64shim：本地内存账本"]
    Back["已有缓存后台"] -->|"Ledger 全量 / Load / Store 内容"| S
    Back -->|"安装 Ledger 完整账本"| C
    Access["目录查询 / 命中判断"] -->|"只查本进程内存"| C
```

完整方法参数、对象路径、返回值与状态码统一定义在[缓存 D-Bus 协议](protocol.md)。复用已有预连接通道；连接同步器负责推送生命周期，Ledger 不注册订阅、不预取内容、不补发增量。available 只表示服务可用状态，不修改预算或策略；不新增 WorkerLease、信号、PropertiesChanged、注册方法或连接。

## 启动与全量边界

```mermaid
sequenceDiagram
    participant C as a64shim
    participant S as Sentry
    C->>C: 建立连接前准备完整 ExecutorControl 对象和本地账本
    C->>S: Ledger()
    S->>S: 捕获一致的全量账本与序号 R
    S-->>C: Ledger 回复：完整账本（序号 R、可用状态、全部目录项）
    C->>C: 一次安装本地账本 R
    S->>C: CacheUpdated：从 R 到 R+2 的全部净变化
    C->>C: 原子应用批次，账本变为 R+2
    C-->>S: CacheUpdated 回复：已应用序号 R+2
    Note over C: 访问只查内存；guest 可继续本地翻译
```

连接同步器把全量捕获作为增量流的边界：捕获 R 时重置该连接的待发基准，完整账本包含的变化不再重复补发，之后的变化从 R 延续。全量回复发送前不发送这个新基准的增量。再次调用 Ledger 时同样建立新边界，不允许旧在途确认把新基准改回旧值。

客户端拉取期间进入“等待全量”状态。尚未安装全量的 CacheUpdated 返回标准 `NotReady`，发送端保留原批次后重试；不在接收 RPC 内拉取全量，也不建立无界启动缓冲。新连接调用 Ledger 获取完整账本，不新增原地重连机制。

## 增量与失步

```mermaid
flowchart LR
    Receive["CacheUpdated 增量"] --> Old{"revision 不大于已应用序号？"}
    Old -->|"是"| Ignore["忽略旧包，返回当前序号"]
    Old -->|"否"| Base{"base_revision 等于本地序号？"}
    Base -->|"是"| Apply["短写锁应用整批，更新序号后回复"]
    Base -->|"否"| Error["OutOfSync；保留原账本"]
    Error --> Sync["同步后台调用 Ledger 重建全量"]
```

两个序号只表达目录变化的连续区间，不是协议版本、租约或 inode 校验框架。例如本地为 10，收到 `10→12` 可以应用；收到 `11→12` 说明缺了一段，不能猜测补齐。CacheUpdated 不兼任全量方法；失步恢复只调用 Ledger，并发生在同步后台，访问路径不等待。

每条连接最多一个 CacheUpdated 在途。待发送变化按 key 合并净结果，保留从基准到目标序号的全部有效差异；不能只丢弃旧增量、保留最后一包。例如 A 新增后 B 新增，合并结果必须同时包含 A/B。同一 key 在该区间新增后又删除，可在确认基准中不存在时抵消。未知结果重试原批次，重复应用由序号消除；不增加额外业务 ACK。

目录变化立即唤醒同步后台，不设固定合并延迟；发送期间的新变化合并为下一批。内存待发状态有界，不持久化增量日志、不修改现有 DB schema。正常情况只传变更项，全量只用于启动与失步恢复。

Ledger/CacheUpdated 后台期限 5s。配置的结构化参数按标准 D-Bus 消息和内存预算限制，不套用内容 RPC 的 64 条/1MiB 限额；实际目录大小与变化量先测量，再裁定更小的应用限额。任何增量包都必须完整覆盖声明的连续区间，不能任意切走一半条目却仍推进到相同序号。Ledger 不返回截断目录；超限明确报错，缓存降级为本地翻译，不靠下一次 Load 偷带配置恢复。

## 本地账本与内容

写入由一个同步器串行执行，使用短写锁将整批增量与序号一起提交；读者不会看到半批目录。执行端目录查询采用内存查表，竞争时按 miss 本地翻译，不等待写者、RPC 或磁盘。Load 内容和 Emission 准备仍在已有缓存后台。

Store Accepted、有效 Remove、本容器淘汰与已确认缺文件产生目录增量。AlreadyPresent、LRU 访问时间、pending→正式文件转换不产生无意义更新。条目存在不保证 Load 时文件仍存在；淘汰不撤销已有 FD、已准备发射物或执行代码。代码正确性由执行端既有机制负责。

“最新”指已接收并应用的最新连续账本。跨进程传输仍有传播窗口，可能导致暂时 miss；不宣称任意时刻全局强一致，也不为此在访问时查询 Sentry。

| 实施范围 | 验证 |
|---|---|
| Sentry 目录与连接同步器 | 全量一致捕获、序号、净变化合并、慢客户端、无锁内 I/O/RPC |
| Rust 统一 ExecutorControl 与本地账本 | 同一对象/接口提供三方法；原子批次、重复、缺口、NotReady、失步后调用 Ledger、零访问 RPC |
| Load/Store 与资源 | 删除旧名和目录枚举模式；唯一 assets XML 更新；无配置 FD/JSON、无第二份 XML或第三方补丁 |
| 交错与性能 | Ledger 回复/推送交错、超时重试、目录过期、增量大小与内存、控制连接延迟；完成后统一质量/差分/baseline |

采用“全量建立 + 增删变化更新”已有 D-Bus ObjectManager 的设计依据；这里保留用户指定的普通 RPC，不引入该标准接口的信号或对象树。[规范](https://dbus.freedesktop.org/doc/dbus-specification.html#standard-interfaces-objectmanager)
