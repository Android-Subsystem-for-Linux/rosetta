# 缓存 D-Bus 契约

[FD 流程图](cache-fd.md) · [存储](cache-storage.md) · [映射 FD 协议](mapping-fd.md) · [assets XML 供给](assets-layout.md)


Introspection XML 的唯一资源名为 dbus/cache-introspection.xml；目录与后端按 assets 布局契约。Cache Server 仅通过统一 Resources 抽象加载到实例；具体 assets/同源 embed 后端由初始化层选择，Introspect 返回内存文本；不在 Go 常量中拼接 XML，不读取解包目录。文档只引用[唯一 XML 源文件](../core/assets/files/dbus/cache-introspection.xml)。

```mermaid
flowchart LR
    C["Rust 缓存线程"] <-->|"预连接 Unix D-Bus P2P"| S["sentry：本容器缓存"]
    C -->|"Fetch：查询数组"| S
    S -->|"结果 / Entry 范围 / UNIX_FD 数组"| C
    C -->|"Publish：Entry 数组 + 内容 FD"| S
    C -->|"Remove：key 数组"| S
```

| 项 | 定义 |
|---|---|
| 对象 / 接口 | `/com/github/rosetta/Sentry/Cache` / `com.github.rosetta.Cache` |
| 连接 | 无 bus daemon、Hello 或服务名查找；复用原生连接 |
| 身份 | 可信初始化绑定 container_id；请求无分区、PID/UID、管理身份凭据或宿主路径 |
| 附加接口 | Introspectable；Peer.Ping/GetMachineId 沿用库语义，不用于身份或后端选择 |
| 业务范围 | 三个批量方法；无 Batch 后缀、信号、属性、租约子对象 |

| 方法 | 输入 | 输出 | 状态 |
|---|---|---|---|
| Fetch | `a(yss)` | `a(yu)a(ussutt)ah` | 0 Hit / 1 Miss / 2 Partial / 3 Unavailable |
| Publish | `a(sstt)h` | `ay` | 0 Accepted / 1 AlreadyPresent / 2 Busy / 3 Unavailable |
| Remove | `a(ss)` | `ay` | 0 Removed / 1 Missing / 2 Busy / 3 Unavailable |

| 字段数组 | 顺序与含义 |
|---|---|
| Fetch Query `(yss)` | mode, group, key；0 精确查询，1 分组预取且 key 为空 |
| Fetch Result `(yu)` | status, returned_count；与输入 Query 一一对应 |
| Fetch Entry `(ussutt)` | query_index, group, key, fd_index, offset, **length** |
| Fetch `ah` | 返回 FD 数组；fd_index 是此数组下标 |
| Publish Entry `(sstt)` | group, key, offset, length；一个完整不可变包的范围 |
| Publish `h` | 已完成内容的 FD；可承载多个 Entry |
| Remove `(ss)` | group, key；输出状态与输入顺序一致 |

**Fetch length 是逻辑内容长度，客户端只按 offset/length 读取，不调用 fstat、NDK 大小或 readlink。** 精确 Hit 返回一条，Miss/Unavailable 返回零条。分组预算截断为 Partial，无游标或全组同一时刻保证；精确查询不返回部分内容。零长度是合法 Hit，不做零长度 mmap；普通 mmap 向下对齐 offset 再取范围。

Fetch 不创建共享内存：pending dup Publish 的已有 FD，已落盘返回正式 O_RDONLY 文件；Snapshot 是取得后保持不可变的读取视图。FD 数字属于接收进程，引用可能共享 seek offset，因此只用位置读取。`h` 是消息附带 FD 的索引。[D-Bus UNIX_FD 规范](https://dbus.freedesktop.org/doc/dbus-specification.html#basic-types)

Publish 的 DBT 生产者在所有版本通过 ndk 0.9 创建 ASharedMemory、映射写完、解除自身写映射、set_prot READ。逻辑空内容的区域至少 1 字节，Entry.length 仍为零。通用客户端可提供自身保证不可变的只读文件；服务在接纳时取得容量并保存范围，Fetch 使用登记长度。可信服务不执行客户端包内的机器码；该内容不构成管理授权。不同物理后端只在服务内部处理。

```mermaid
sequenceDiagram
    participant C as 生产者
    participant S as sentry
    C->>S: Publish Entry[] + FD
    S->>S: 接管引用、短锁登记
    S-->>C: 每条独立状态
    C->>C: 关闭生产者 FD
    S->>S: 后台持久化，文件先发布再登记
```

Accepted 表示后续本容器 Fetch 可见，不保证落盘。相同 group/key 先发布者保留，同批重复也如此；不逐字比对，不覆盖，不跨容器去重。各条独立接纳，不承诺批次原子性。生产者在调用开始后不得改变内容；不等 EOF，不返回管道/Editor。

Remove 撤销本容器 pending 并尽力 unlink 正式文件；不撤销已有 Snapshot 或执行块，不发送代码失效通知。与在途 Publish 并发不保证该发布以后不出现；无后续发布时对象移除。源码变化由执行端处理。

| 限额 / 错误 | 契约 |
|---|---|
| 输入 / 返回 | 各最多 64 条；返回最多 64 FD；空批次合法；输入 payload / 返回内容各最多 1MiB，单包超限不截取 |
| InvalidArgs | signature、mode、范围、整数溢出或 FD 引用错误 |
| LimitsExceeded | 请求超限 |
| Unknown object/interface/method | 标准 D-Bus 错误；失联按 miss/Unavailable，无旧接口或 Binder 回退 |
| 取消 / 期限 / 断线 | 库 serial/reply/取消语义；默认 100ms，只影响后台 |
| 未知结果重试 | Publish 同一不可变 key、Remove 均幂等，不覆盖 |
| 数据问题 | 缺文件、损坏、短读、恢复失败按 miss/Unavailable |

接收端关闭/解除映射；迟到回复、取消、解析失败关闭无人接管 FD。发送端持有至消息发送结束，Store pending 引用独立；CLOEXEC。停止时取消可丢弃任务，在途 I/O 自持 FD，不让 guest 等待磁盘 drain。

Go 使用上游 Handler/ArgumentDecoder 接管标准回复，以 SendWithContext 同步发送 MethodReply/Error，再关闭回复 FD；保留原 serial。发送完成只证明本地可关闭，不代表远端接收或持久化。无 godbus 补丁、私有 framing 或额外业务 ACK。

文件、group/key、容器隔离、数据库、崩溃恢复与删除顺序由 [存储](cache-storage.md) 定义；启动 Binder 能力探测独立定义于 [启动页](startup-memory.md)，不属于缓存方法。接口与格式不编号、无旧版迁移。
