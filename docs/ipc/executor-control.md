# ExecutorControl 与映射 FD

[文档目录](../README.md)

**Sentry 面向一个 ExecutorControl 对象，在同一个接口上调用 Tgkill、DeliverMappingFd、CacheUpdated。** 这是 Worker/executor 角色的原生运行接口。

```mermaid
flowchart LR
    S["Sentry"] --> C["control.Client<br/>一个 ExecutorControl 客户端"]
    C -->|"同一条预连接 D-Bus"| E["ExecutorControl<br/>同一个对象、同一个接口"]
    E --> T["Tgkill：投递信号"]
    E --> F["DeliverMappingFd：接管映射 FD"]
    E --> P["CacheUpdated：应用账本增量"]
    P --> L["本进程缓存账本"]
```

| 项 | 目标定义 |
|---|---|
| 接收角色 | Worker/executor 内的 a64shim |
| 对象路径 | `/com/github/rosetta/Executor` |
| 接口 | `com.github.rosetta.ExecutorControl` |
| 方法 | `Tgkill`、`DeliverMappingFd`、`CacheUpdated` |
| 生命周期 | 与该 executor 的原生控制连接一致，借出/归还空闲 stub 不替换对象 |

同一连接的另一端由 Sentry 提供 Cache 对象，接收 Ledger/Load/Store/Remove。Sentry 的缓存服务和 executor 的控制对象各自承担一个方向的职责。

## Tgkill：投递原始信号

调用方向：Sentry → executor。

| 输入参数 | 类型 | 含义 |
|---|---|---|
| `tgid` | 有符号 32 位整数 | 原宿主调用的目标进程 ID |
| `tid` | 有符号 32 位整数 | 原宿主调用的目标线程 ID |
| `signo` | 有符号 32 位整数 | 原宿主调用的信号编号 |

| 返回值 | 类型 | 含义 |
|---|---|---|
| `errno` | 有符号 32 位整数 | 成功为 0，失败保留原错误码 |

保留现有目标检查、原始参数与 errno。SIGKILL 会终结接收方，发送方不等待回复；结果不明时不重发。此方法不读取缓存账本、不取得缓存锁。

## DeliverMappingFd：接管下一次映射所用 FD

调用方向：Sentry → executor。

| 输入参数 | 类型 | 含义 |
|---|---|---|
| `source_fd` | 无符号 64 位整数 | 原 mmap 参数中的文件描述符标识，不是新请求序号 |
| `fd` | Unix 文件描述符 | 待映射文件；接收方取得独立的文件描述符所有权 |

| 返回值 | 类型 | 含义 |
|---|---|---|
| `errno` | 有符号 32 位整数 | 成功接管为 0，失败返回错误码 |

保留单个待用 FD 槽和原 syscallThreadMu 顺序。未知结果关闭不确定链，不重试。原 mmap 参数、共享消息与 futex 均不变，详见[映射交付顺序](executor-control.md#映射-fd-交付顺序)。

## 映射 FD 交付顺序

```mermaid
sequenceDiagram
    participant S as sentry
    participant D as 已有 native D-Bus
    participant W as executor 原生端
    S->>S: 持有原 syscallThreadMu
    S->>D: DeliverMappingFd(source_fd, fd)
    D->>W: 标准 UNIX_FD
    W-->>S: 普通回复：已接管
    S->>W: 原 mmap 参数、共享消息与 futex 唤醒
    W->>W: 消费待用 FD，执行 mmap
    W-->>S: 原返回值与 futex 唤醒
```

原 syscallThreadMu 串行化 FD 交付与下一次 mmap。接收端只有一个待用 FD 槽，请求成功或失败都消费对应 FD。

```mermaid
flowchart LR
    Call["交付 FD"] --> Result{"结果明确？"}
    Result -->|"成功"| Mmap["提交原 mmap 请求"]
    Result -->|"超时 / 断线 / 错误 / EBUSY"| Close["关闭不确定链，清理 FD"]
    Close --> Wake["唤醒原等待者"]
```

未知结果不重试，关闭不确定链并清理 FD、唤醒原等待者。原 mmap/munmap/mprotect 参数、寄存器、共享消息与 futex 不变；无独立 courier、单字节标记、第三个引导 FD 或 reset/clear/epoch 方法。

## CacheUpdated：应用缓存账本增量

调用方向：Sentry → executor，同一 ExecutorControl 对象和接口。完整参数、数组结构、返回值与错误统一定义在[缓存协议](../storage/cache/protocol.md#cacheupdated推送账本增量)。

接收方法只原子应用本地账本增量；失步恢复由缓存后台调用 Ledger，不在接收方法内反向 RPC、访问磁盘或等待后台。它不代办 Store、不传内容 FD、不通知执行代码失效。

## 生命周期与内部边界

```mermaid
sequenceDiagram
    participant E as executor
    participant S as Sentry
    E->>E: 创建映射接收槽和本地账本（尚未就绪）
    E->>E: 注册完整 ExecutorControl 对象
    E->>S: 建立原有 D-Bus 控制连接
    E->>S: 缓存后台调用 Ledger 获取完整账本
    S-->>E: Ledger 回复：完整账本
    E->>E: 安装账本，CacheUpdated 可应用后续增量
    S->>E: 同一对象上的 Tgkill / DeliverMappingFd / CacheUpdated
```

Rust 由现有 ControlServer 一次注册 ExecutorControl，对象持有映射接收槽和本地账本的共享引用。CacheRuntime 使用同一账本和既有缓存后台，不另注册缓存配置对象。账本未就绪时 CacheUpdated 返回 NotReady；Tgkill 与映射交付仍可处理。

Go 的 `control.Client` 是唯一 executor 控制客户端，提供这三个具名方法并统一管理路径、接口和连接。Sentry 的配置同步器通过该客户端推送；缓存 Store 负责目录与内容，不持有另一个远程配置客户端。

统一对象不意味着用一个大锁或一条业务队列串行处理三个方法。信号、映射接收槽、账本各自保留必要的短锁；Tgkill 不等待 CacheUpdated 或内容后台完成。消息仍共用 D-Bus 连接，传输竞争纳入验收。

关闭控制连接时一起结束对象与配置同步任务，原死亡唤醒语义保留。借出/归还空闲 executor 不重新注册、不重复调用 Ledger、不改变映射序列。

使用上游公开 godbus/zbus API 与标准 UNIX_FD，不 fork/patch 库。Introspection XML 与同一对象的三个方法一致；缓存流量竞争、交付延迟、FD 所有权、EINTR、未知结果和死亡唤醒纳入[验收](../development/validation.md)。
