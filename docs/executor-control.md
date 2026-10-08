# ExecutorControl：统一 executor 原生控制端

[目标架构](target-architecture.md) · [缓存同步](cache-configuration-review.md) · [缓存方法参数](cache-dbus-protocol.md) · [映射交付顺序](mapping-fd.md)

**Sentry 面向一个 ExecutorControl 对象，在同一个接口上调用 Tgkill、DeliverMappingFd、CacheUpdated。** 这是 executor 角色的原生运行接口；Sandbox/probe 不提供该对象。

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
| 接收角色 | Sandbox/executor 内的 a64shim |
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

保留单个待用 FD 槽和原 syscallThreadMu 顺序。未知结果关闭不确定链，不重试。原 mmap 参数、共享消息与 futex 均不变，详见[映射交付顺序](mapping-fd.md)。

## CacheUpdated：应用缓存账本增量

调用方向：Sentry → executor。**在上述同一个对象、同一个接口上调用。**

| 输入参数 | 类型 | 含义 |
|---|---|---|
| `base_revision` | 无符号 64 位整数 | 本批变化开始前的账本序号 |
| `revision` | 无符号 64 位整数 | 本批变化全部应用后的账本序号 |
| `available` | 布尔值 | 到目标序号时缓存服务是否可用 |
| `upsert` | 目录项数组 | 新增或更新的包，每项含 group/key 字符串、length 无符号 64 位整数 |
| `removed` | 缓存标识数组 | 移除的包，每项含 group/key 字符串 |

| 返回值 | 类型 | 含义 |
|---|---|---|
| `applied_revision` | 无符号 64 位整数 | 接收方已应用的账本序号 |

数组项和错误的完整定义见[CacheUpdated 参数说明](cache-dbus-protocol.md)。

仅将整批增量交给本地账本原子应用；失步恢复由已有缓存后台调用 Ledger，接收方法内不做反向 RPC、磁盘访问或等待后台。它不代办 Store、不传内容 FD、不通知执行代码失效。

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

## 实施与删除

| 实施 | 清理 |
|---|---|
| Rust 将现有 SandboxControl 扩为统一 ExecutorControl，连接前备好账本引用 | 删除独立 CacheConfiguration 对象/接口方案 |
| Go 在同一个 control.Client 增加 CacheUpdated，三个方法共用目标路径和接口 | 不新增 ConfigurationClient、第二条连接或配置对象注册 |
| 控制端改用本页目标名称，XML/Introspect 与探针一起对齐 | 删除旧 SandboxControl 名称/路径，不保留别名 |
| 保留配置全量/增量语义与内容 Load/Store/Remove | 不修改 systrap、Binder 角色或 MemoryFile 后端 |
| 核对同一对象的三个方法、启动 NotReady、缓存流量下信号/映射延迟 | 代码完成后统一质量、差分、性能与 baseline 验证 |
