# 目标架构

[AIDL](aidl-architecture.md) · [进程身份与权限](process-boundaries.md) · [内存探测](startup-memory.md)

**Supervisor 管理身份与生命周期；可信服务按固定角色工作；Sandbox 只执行 guest；MemoryProbe 是一次性工具。**

```mermaid
flowchart TB
    UI["UI / runsc"] --> Sup["Supervisor<br/>Kotlin / Room<br/>唯一产品 FGS"]
    subgraph Trusted["可信 system 服务 · 普通应用 UID"]
        S["sentry<br/>Go / gVisor / 容器缓存"]
        G["gofer<br/>LISAFS / xattr"]
        GPU["GPU 服务<br/>未来独立角色"]
    end
    Sup -->|"按启动描述绑定、管理"| Trusted
    Sup -->|"执行引导与生命周期"| W["Sandbox · isolatedProcess<br/>a64shim / guest DBT"]
    Sup -->|"临时绑定，结束后退出"| P["MemoryProbe · isolatedProcess<br/>JNA + libc / 固定 4KiB"]
    S <-->|"原版 systrap + native D-Bus"| W
    S <-->|"LISAFS"| G
    S -."GPU 数据协议按功能另定".-> GPU
    Sup --> DB[("同一个 rosetta.db")]
    S -->|"native_cache_objects"| DB
    G -->|"xattr_overlay"| DB
```

| 进程类别 | 出生后的约束 |
|---|---|
| Supervisor | Kotlin 管理与 Room；不加载 Go/a64shim；决定启动描述、归属、组件与回收 |
| system 服务 | SystemService 只复用进程壳；sentry/gofer/GPU 的角色、归属、启动配置固定，不在活进程切换角色 |
| Sandbox | 不可信 guest 的宿主；只有 DBT 引导、线程及退出接口，不获得管理 Binder |
| MemoryProbe | 无 guest、DBT、Go、数据库或常驻服务；仅复用 JNA 直调 libc，成功结果全局复用 |

这里的 system 是应用内部的可信服务，不是 Android 的 system_server，也不获得系统 UID 或额外平台权限。Go/Rust 不理解 Android 组件槽位。

| 主题 | 页面 |
|---|---|
| 身份与能力边界 | [进程身份与权限](process-boundaries.md)、[AIDL](aidl-architecture.md) |
| 生命周期与管理 | [Worker 生命周期](worker-lifecycle.md)、[Supervisor](supervisor-kotlin.md) |
| 内存后端与兼容 | [一次性探测](startup-memory.md)、[宿主调用](host-compatibility.md) |
| 缓存与数据库 | [缓存 FD](cache-fd.md)、[存储](cache-storage.md)、[Room](supervisor-database.md) |
| 原生协议与执行 | [缓存 D-Bus](cache-dbus-protocol.md)、[映射 FD](mapping-fd.md)、[DBT](dbt-execution.md) |
| 完成标准 | [交付要求](implementation-review.md)、[验收](acceptance.md) |
