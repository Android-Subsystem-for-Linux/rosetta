# 进程生命周期

[总览](target-architecture.md) · [身份边界](process-boundaries.md) · [探测](startup-memory.md)

**启动记录不可变；绑定引用代表具体实例；死亡后才能复用组件。**

```mermaid
flowchart LR
    Sup["Supervisor · 唯一 FGS"] -."AMS 重要绑定".-> S["可信 sentry"]
    Sup -."AMS 重要绑定".-> G["固定角色 gofer"]
    Sup -."AMS 重要绑定".-> W["Sandbox · guest"]
    S -."自身绑定".-> S
    S -."独立重要绑定".-> G
    S -."独立重要绑定".-> W
    S <-->|"原生数据协议"| W
```

SystemService 只提供角色共同的进程壳。首个启动描述冻结 sentry/gofer/未来 GPU 的身份和角色配置；活进程不换角色、不换容器。运行资源初始化只能执行一次，后续恢复仅重连管理通道。

```mermaid
sequenceDiagram
    participant K as 新 Supervisor
    participant S as 已存活的可信 sentry
    participant A as AMS
    K->>A: 绑定既有 sentry，不使用 AUTO_CREATE
    A-->>K: ISentry
    K->>S: 查询固定启动描述并重连管理通道
    S-->>K: 现有内核状态与子进程绑定引用
    K->>A: 接续对应引用的重要绑定
    K->>K: 确认引用相同后认养
```

Sandbox 不自注册、不获得 Supervisor Binder、不自报权威身份。恢复依据可信 sentry 保存的子引用；接续使用能让服务存活的 AMS 绑定，返回的 Binder 必须与原引用相同；若发生替代实例则拒绝并撤销绑定，不把它认养为原实例。PID 复用或 Sandbox 伪造诊断信息不得导致误认养、跨归属或误杀。

```mermaid
flowchart TB
    Delete["删除容器"] --> Stop["停止旧生产者，撤销所持绑定"]
    Stop --> Dead["确认对应 Binder 死亡"]
    Dead --> Rows["删除本容器缓存记录"]
    Rows --> Files["删除本容器缓存文件"]
    Files --> Release["释放容器 ID 与组件"]
    Release --> New["同名新建：新的启动实例，空分区"]
```

同一启动实例复用一个容器 endpoint，并发删除只执行一次清理。停止记录仍可查询、删除；退出通知只生效一次，晚订阅回放终态。旧 endpoint 的迟到调用不能修改同名新实例。文件或数据库删除失败时保留容器 ID。

MemoryProbe 属于独立全局探测操作，临时绑定在操作结束时释放；没有容器 Worker 记录、父 Worker 绑定或 Client 集合。
