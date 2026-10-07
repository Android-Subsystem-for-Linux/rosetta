# 目标方案阅读顺序

```mermaid
flowchart LR
    A["进程职责"] --> B["固定身份与能力边界"]
    B --> C["AIDL 与一次性工具"]
    C --> D["运行资源与缓存"]
    D --> E["交付与验收"]
```

| 顺序 | 页面 |
|---|---|
| 1 | [总览](target-architecture.md) |
| 2 | [身份与权限](process-boundaries.md)、[AIDL](aidl-architecture.md) |
| 3 | [一次性探测](startup-memory.md)、[生命周期](worker-lifecycle.md) |
| 4 | [Supervisor](supervisor-kotlin.md)、[Room](supervisor-database.md) |
| 5 | [缓存 FD](cache-fd.md)、[存储](cache-storage.md)、[D-Bus](cache-dbus-protocol.md) |
| 6 | [DBT](dbt-execution.md)、[映射 FD](mapping-fd.md)、[宿主兼容](host-compatibility.md) |
| 7 | [交付要求](implementation-review.md)、[删除范围](cleanup-files.md)、[验收](acceptance.md) |

所有正文只描述目标职责、接口、数据和约束；原始差分与研究依据作为技术附件。
