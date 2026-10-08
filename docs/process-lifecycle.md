# 进程、恢复与回收

[记录](process-records.md) · [Supervisor](supervisor-kotlin.md) · [stub 复用](executor-reuse.md)

```mermaid
flowchart TB
    C["Supervisor 编排"] --> SM["SystemManager"]
    C --> BM["SandboxManager"]
    SM --> S["sentry：容器所有者"]
    SM --> G["gofer：属于 sentry"]
    BM --> E["executor：属于 sentry"]
    BM --> P["probe：属于全局操作"]
    E --> Pool["活跃 / 清理 / 空闲<br/>池留在原 sentry"]
    S --> Stop["明确停止与死亡确认"]
    G --> Stop
    Pool --> Stop
    P --> Stop
    Stop --> Free["各家族 DAO 释放组件"]
```

| 所有者 | 持有与释放 |
|---|---|
| Supervisor | 两类启动记录、各自组件占用和管理绑定 |
| sentry | 自身既有保活；gofer 与活跃/清理/空闲 executor 的真实重要绑定；原地址空间池 |
| HostPlatform/SandboxManager | 一个临时 probe；操作结束回收，不进入 executor 池 |
| probe | 本次固定 FD 与映射，用完释放，停止退出 |

认养指接回仍存活的原实例，不是重新启动它。Supervisor 更替不清空存活 sentry 的池。就绪前按下图恢复；重新绑定不使用 AUTO_CREATE，不重复 initialize/attach。[自动创建规则](https://developer.android.com/reference/android/content/Context#BIND_AUTO_CREATE)

初建时sentry持有的子实例重要连接使用BIND_AUTO_CREATE + BIND_IMPORTANT，实际维持Service存活；建立连接后必须匹配已创建的原Binder。这个保活连接由存活sentry持续持有，Supervisor认养仅接续管理连接，不重新创建资源。

```mermaid
sequenceDiagram
    participant C as 新 Supervisor
    participant SM as SystemManager
    participant S as 存活 sentry
    participant BM as SandboxManager
    C->>SM: 按记录接回原 sentry
    SM->>S: describeProcess / reconnectHost
    S-->>C: 原状态、唯一GoferBinding（可空）、ExecutorSnapshot[]
    C->>SM: 接回原 gofer / 核对可信出生
    C->>BM: 接回活跃、清理及空闲 executor
    Note over C,BM: 原 ID、组件和 Binder 必须对应；不根据 Sandbox 自报身份认养
    C->>BM: 回收未完成 probe / 无存活所有者的 executor
    C->>C: 清理完成后打开就绪门
```

未完成 probe 清理后重试，已完成探测可从存活可信 sentry 接回。STARTING 的不完整引导不冒充 READY；回收后新建。存活 sentry 没有声明的子记录不能恢复为新地址空间。失去 sentry 时其全部 gofer/executor 都回收，包含空闲实例。

停止按原实例自终止、撤销实际绑定、等待 Binder 死亡处理。无法确认终结时保留组件占用和失败记录；不把 stopSelf、unbind 或超时等同进程死亡。绑定失败尚未取得 Binder 时，也先取消创建/清理对应组件再允许复用。[连接回调语义](https://developer.android.com/reference/android/content/ServiceConnection)

```mermaid
flowchart LR
    Delete["删除容器 / 关闭新申请"] --> Pool["关闭池 / 禁止再借出归还"]
    Pool --> Stop["停止guest / 回收全部executor、gofer<br/>关闭sentry并确认其死亡"]
    Stop --> Dead["确认生产者死亡与引用终态"]
    Dead --> Cache["删除本容器缓存 / 自有数据"]
    Cache --> Rows["按FK顺序删除角色、进程、容器记录"]
    Rows --> Name["释放容器 ID"]
```

并发删除只清理一次，晚订阅回放退出结果；旧 container endpoint 绑定原 SentryId，不能修改同名新容器。删除失败保留容器ID；不删除其他容器共享的根文件源或其他容器的文件元数据分区。probe 不受单个容器删除影响；Supervisor 主动关闭或操作取消会回收它。

## 设备重启边界

设备重启使旧 Android 进程全部终结；不能再按同一次启动内的 Binder 认养处理。

```mermaid
flowchart LR
    Start["Supervisor 启动"] --> Boot["读取系统 BOOT_COUNT"]
    Boot --> Same{"与 DB 启动次数相同？"}
    Same -->|是| Adopt["原 Binder / 固定角色认养"]
    Same -->|否| Tx["Room 事务退役旧进程记录<br/>原容器置为 stopped"]
    Tx --> Keep["保留宿主文件元数据 / 可丢弃缓存"]
    Keep --> Ready["进入可服务状态"]
```

Supervisor 生命周期记录仅一行，保存系统启动次数；System/Sandbox 仍使用各自记录与类型。启动次数改变是旧进程终结的依据，不以连接超时假定死亡。首次空库直接登记当前次数；不做数据迁移。BOOT_COUNT 读取失败应明确报错，不能伪装成重启。按已批准方案实现。

设备重启后保留的 stopped 容器没有活 sentryId，仍可枚举、查询状态、订阅已发生的退出和删除；start/exec/pause/resume 明确拒绝，signal 对已终结实例无需再调 Binder。删除时清理该容器的缓存与宿主文件元数据分区。
