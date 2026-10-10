# 缓存 D-Bus 方法与参数

[文档目录](../../README.md)

[Ledger](#ledger取完整账本) · [CachesUpdated](#cachesupdated推送账本增量) · [Load](#load取缓存内容) · [Store](#store保存缓存内容) · [Remove](#remove删除缓存内容)

**缓存方法共五个：Ledger、CachesUpdated、Load、Store、Remove。完整账本是 Ledger 的返回数据，没有名为 Snapshot 的方法。**

本页定义目标接口；缓存内部优化与映射同步保持[独立边界](../../ipc/replication.md)，五个缓存方法职责和参数保持本页定义。参数使用完整类型名称，数组中的每项结构分别列出。表内字段顺序就是传输顺序。

```mermaid
flowchart LR
    C["a64shim"] -->|"Ledger：取完整账本"| S["Sentry"]
    S -->|"CachesUpdated：推送账本增量"| C
    C -->|"Load：取内容"| S
    C -->|"Store：保存内容"| S
    C -->|"Remove：删除内容"| S
```

| 接收方 | 对象路径 | 接口 | 接收的方法 |
|---|---|---|---|
| Sentry | `/com/github/rosetta/Sentry/Cache` | `com.github.rosetta.Cache` | Ledger、Load、Store、Remove |
| executor 内的 a64shim | `/com/github/rosetta/Executor` | `com.github.rosetta.ExecutorControl` | CachesUpdated；同一接口还提供 Tgkill、FilesUpdated |

复用原生 Unix D-Bus 点对点连接，无 bus daemon、Hello 或服务名查找。可信初始化绑定容器；参数不传容器分区选择、PID/UID、管理凭据或宿主路径。标准 Introspectable、Peer.Ping/GetMachineId 不属于缓存业务方法。

## Ledger：取完整账本

**调用方向：a64shim → Sentry。输入参数：无。**

返回值：

| 返回值 | 类型 | 含义 |
|---|---|---|
| `revision` | 无符号 64 位整数 | 这份完整账本的序号 |
| `available` | 布尔值 | 当前缓存服务是否可用，不表示预算或权限策略 |
| `entries` | 目录项数组 | 本容器在该序号下的全部缓存目录项，不截断 |

`entries` 中每个目录项：

| 字段 | 类型 | 含义 |
|---|---|---|
| `group` | 字符串 | 缓存分组标识 |
| `key` | 字符串 | 组内不可变缓存包的标识 |
| `length` | 无符号 64 位整数 | 该包的逻辑字节数 |

启动或失步恢复时调用。回复只含账本数据，不返回文件描述符、不预取内容、不承担订阅注册。超限或无法完成全量捕获时返回错误，不返回半份账本。

## CachesUpdated：推送账本增量

**调用方向：Sentry → executor 内的 a64shim。通过与 Tgkill、FilesUpdated 相同的 ExecutorControl 对象和接口调用，将整批变化应用到本地内存账本。**

输入参数：

| 参数 | 类型 | 含义 |
|---|---|---|
| `base_revision` | 无符号 64 位整数 | 本批变化开始前的账本序号 |
| `revision` | 无符号 64 位整数 | 本批变化全部应用后的账本序号 |
| `available` | 布尔值 | 到目标序号时缓存服务是否可用 |
| `upsert` | 目录项数组 | 新增或更新的缓存包；每项含 group 字符串、key 字符串、length 无符号 64 位整数，与 Ledger 相同 |
| `removed` | 缓存标识数组 | 从账本移除的缓存包 |

`removed` 中每个缓存标识：

| 字段 | 类型 | 含义 |
|---|---|---|
| `group` | 字符串 | 缓存分组标识 |
| `key` | 字符串 | 要移除的缓存包标识 |

返回值：

| 返回值 | 类型 | 含义 |
|---|---|---|
| `applied_revision` | 无符号 64 位整数 | 接收方回复时已经应用的账本序号 |

同一 key 在一批中只有一个最终操作，不同时出现在 `upsert` 和 `removed`。本地为 10 时，`10 → 12` 表示包含这整个区间的净变化。旧包或重复包忽略并返回当前序号。

| 错误 | 含义 |
|---|---|
| `NotReady` | 首次 Ledger 的完整账本尚未安装；发送方保留批次并重试 |
| `OutOfSync` | 起始序号与本地序号不一致；保留原账本，由同步后台重新调用 Ledger |

CachesUpdated 不传文件描述符、不拉取全量、不删除缓存内容。移除目录项只更新本地账本；已持有的内容引用和执行代码不受影响。

## Load：取缓存内容

**调用方向：a64shim → Sentry。按完整的 group/key 精确查询，可批量调用。**

输入参数：

| 参数 | 类型 | 含义 |
|---|---|---|
| `queries` | 查询项数组 | 要加载的缓存包，返回结果与输入顺序对应 |

`queries` 中每个查询项：

| 字段 | 类型 | 含义 |
|---|---|---|
| `group` | 字符串 | 缓存分组标识 |
| `key` | 字符串 | 要加载的缓存包标识 |

返回值：

| 返回值 | 类型 | 含义 |
|---|---|---|
| `results` | 查询结果数组 | 每个查询的状态和返回条数，与 queries 一一对应 |
| `entries` | 内容范围数组 | 命中内容的标识、文件描述符下标和读取范围 |
| `fds` | Unix 文件描述符数组 | 接收进程取得的内容文件描述符 |

`results` 中每个查询结果：

| 字段 | 类型 | 含义 |
|---|---|---|
| `status` | 无符号 8 位整数 | 下表定义的查询状态 |
| `returned_count` | 无符号 32 位整数 | 命中为 1，未命中或不可用为 0 |

| 状态值 | 名称 | 含义 |
|---|---|---|
| 0 | Hit | 命中完整缓存包 |
| 1 | Miss | 没有该缓存包 |
| 3 | Unavailable | 缓存不可用或内容无法返回 |

`entries` 中每个内容范围：

| 字段 | 类型 | 含义 |
|---|---|---|
| `query_index` | 无符号 32 位整数 | 对应 queries 的下标，从 0 开始 |
| `group` | 字符串 | 命中包的分组标识 |
| `key` | 字符串 | 命中包的标识 |
| `fd_index` | 无符号 32 位整数 | 对应 fds 的下标，从 0 开始 |
| `offset` | 无符号 64 位整数 | 本包在内容对象中的字节起点 |
| `length` | 无符号 64 位整数 | 本包的逻辑字节数，客户端唯一的长度依据 |

**客户端只按 offset/length 读取，不调用 fstat、NDK 大小或 readlink。** 零长度可以命中，不做零长度 mmap；普通 mmap 向下对齐 offset 后取范围。内容不截断，Load 不枚举目录，也不携带或更新配置。

Load 不创建共享内存：未落盘时保留 Store 已有 payload 引用到发送完成，由标准 SCM_RIGHTS 交付独立引用，已落盘时打开正式只读文件。读取期间保持取得的不可变内容引用。引用可能共享 seek offset，所以使用位置读取。

## Store：保存缓存内容

**调用方向：a64shim → Sentry。保存已经完成的不可变缓存包，可批量调用。**

输入参数：

| 参数 | 类型 | 含义 |
|---|---|---|
| `entries` | 待保存内容范围数组 | 一个或多个完整缓存包在 payload 中的范围 |
| `payload` | Unix 文件描述符 | 已完成的不可变内容，一个内容对象可承载多个包 |

`entries` 中每个待保存内容范围：

| 字段 | 类型 | 含义 |
|---|---|---|
| `group` | 字符串 | 缓存分组标识 |
| `key` | 字符串 | 组内不可变缓存包的标识 |
| `offset` | 无符号 64 位整数 | 本包在 payload 中的字节起点 |
| `length` | 无符号 64 位整数 | 本包的逻辑字节数 |

返回值：

| 返回值 | 类型 | 含义 |
|---|---|---|
| `statuses` | 无符号 8 位整数数组 | 每条内容独立的接纳结果，与 entries 顺序一致 |

| 状态值 | 名称 | 含义 |
|---|---|---|
| 0 | Accepted | 已接纳，后续本容器 Load 可见；不保证已落盘 |
| 1 | AlreadyPresent | 相同 group/key 已存在，保留原包 |
| 2 | Busy | 队列或待落盘预算已满，暂未接纳 |
| 3 | Unavailable | 缓存不可用，未接纳 |

```mermaid
sequenceDiagram
    participant C as a64shim 缓存后台
    participant S as Sentry
    C->>S: Store（待保存范围数组，内容文件描述符）
    S->>S: 接管引用，短锁登记
    S-->>C: Store 回复：各条接纳状态
    C->>C: 关闭生产者文件描述符
    S->>S: 后台持久化，文件先发布再登记
```

DBT 生产者创建 CLOEXEC/ALLOW_SEALING memfd，写完并解除自身可写共享映射后添加 WRITE/GROW/SHRINK/SEAL。零字节内容的逻辑 length 为零，不做零长度映射。详细创建与失败语义见[缓存 FD](fd.md)。通用客户端可提供自身保证不可变的只读文件；服务在接纳时取得容量并保存范围，Load 使用登记长度。

各条独立接纳，不承诺批次原子性。同批重复也保留先接纳者；不逐字比对、不覆盖、不跨容器去重。调用开始后生产者不得改变内容。服务不执行包内机器码，内容不构成管理授权。Store 回复不携带配置，不等待 EOF、不返回管道或 Editor 编辑会话。

## Remove：删除缓存内容

**调用方向：a64shim → Sentry。辅助删除接口，可批量调用。**

输入参数：

| 参数 | 类型 | 含义 |
|---|---|---|
| `keys` | 缓存标识数组 | 要删除的缓存包 |

`keys` 中每个缓存标识：

| 字段 | 类型 | 含义 |
|---|---|---|
| `group` | 字符串 | 缓存分组标识 |
| `key` | 字符串 | 要删除的缓存包标识 |

返回值：

| 返回值 | 类型 | 含义 |
|---|---|---|
| `statuses` | 无符号 8 位整数数组 | 每条删除结果，与 keys 顺序一致 |

| 状态值 | 名称 | 含义 |
|---|---|---|
| 0 | Removed | 已移除该缓存包 |
| 1 | Missing | 该缓存包不存在 |
| 2 | Busy | 删除队列已满，暂未完成 |
| 3 | Unavailable | 缓存不可用 |

Remove 撤销本容器待落盘对象并尽力删除正式文件，不撤销已有内容引用或执行块，不发送代码失效通知。与在途 Store 并发时，随后仍可能重新保存同一 key；源码变化由执行端处理。Remove 回复不携带配置。

## 共同限制与资源所有权

| 范围 | 契约 |
|---|---|
| Load / Store / Remove 内容批次 | 各最多 64 条；Load 最多返回 64 个文件描述符；空批次合法 |
| Load / Store 内容字节 | 每次输入 payload 或返回内容各最多 1MiB；单包超限不截取 |
| Ledger / CachesUpdated 账本数据 | 不套用内容批次的 64 条或 1MiB 限额；按标准 D-Bus 消息与内存预算限制；不能截断全量或连续增量 |
| InvalidArgs | 参数类型、范围、整数溢出或文件描述符引用错误 |
| LimitsExceeded | 请求超限 |
| Unknown object/interface/method | 标准 D-Bus 错误；无旧接口或 Binder 回退 |
| 取消、期限、断线 | 内容 RPC 默认 100ms，Ledger/CachesUpdated 后台期限建议 5s；访问路径不等待 |
| 结果未知后的重试 | Store 的同一不可变 key、Remove 均幂等；CachesUpdated 重试原批次，以账本序号消除重复 |
| 数据问题 | 缺文件、损坏、短读、恢复失败按未命中或不可用处理 |

账本变化由独立 CachesUpdated 推送；Load/Store/Remove 的回复不附带账本。全量与增量的次序见[同步流程](ledger.md)。

接收端用完关闭文件描述符、解除映射；迟到回复、取消、解析失败时关闭无人接管的文件描述符。发送端持有到消息发送结束；Store 待落盘对象独立持有引用。设置 CLOEXEC。停止时取消可丢弃任务，在途 I/O 自持引用，不让 guest 等待磁盘 drain。

Go 使用上游 Handler/ArgumentDecoder 接管标准回复，SendWithContext 同步发送 MethodReply/Error，保留原 serial，再关闭回复文件描述符。发送完成只证明发送端可关闭，不代表远端接收或持久化。Unix 文件描述符通过标准 D-Bus 传递，库处理消息中的索引编码。[D-Bus UNIX_FD 规范](https://dbus.freedesktop.org/doc/dbus-specification.html#basic-types)

Introspection XML 的唯一资源为 [dbus/cache-introspection.xml](../../../core/assets/files/dbus/cache-introspection.xml)。业务只通过 Resources 加载，后端由入口选择；不内联 XML、不读取解包目录、不 fork godbus、不增加私有 framing 或额外业务 ACK。

文件、缓存标识、容器业务分区、数据库和恢复见[存储](storage.md)。直接memfd见[内存](../../runtime/memory.md)，产品没有Binder能力探测。接口与格式不编号，无旧版迁移。
