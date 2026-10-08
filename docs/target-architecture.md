# 目标架构

[本轮一次性 review](target-review.md) · [进程架构](architecture-review.md) · [角色](process-roles.md) · [数据模型](process-records.md)

Guest 使用上游虚拟初始 namespace、Sentry 的树外扩展直接提供宿主文件 DB 元数据的目标已采纳；[具体设计](guest-identity-review.md)已纳入批准的总 review。rootfs/bind 直接使用原宿主文件，UID/GID/mode/ACL/xattr 同一后端；LISAFS 协议保持上游，可选扩展缺席时保留原行为；无 COW/根可写上层，仅独立 tmpfs 保留临时语义。三层角色与管理身份不变。

**只有 Supervisor、System/Sandbox 两类进程宿主，以及各自封闭的角色。**

```mermaid
flowchart TB
    subgraph L1["管理层"]
        Sup["Supervisor · Kotlin / Room<br/>唯一产品 FGS"]
        SM["SystemManager"]
        BM["SandboxManager"]
        Sup --> SM
        Sup --> BM
    end
    subgraph L2["进程宿主层"]
        System["SystemService<br/>应用 UID / 可信"]
        Sandbox["SandboxService<br/>isolatedProcess"]
    end
    subgraph L3["角色层：每个进程只选一个"]
        S["sentry · Go / gVisor"]
        G["gofer · Go / 上游 LISAFS"]
        GPU["gpu · 后续扩展"]
        E["executor · a64shim / 纯 Rust DBT"]
        P["probe · JNA / libc<br/>一次性工具"]
    end
    SM --> System
    BM --> Sandbox
    System --> S
    System --> G
    System -.-> GPU
    Sandbox --> E
    Sandbox --> P
```

System 使用普通应用 UID，是本产品的可信服务宿主，不是 Android system_server。System 只能装 SystemRole，Sandbox 只能装 SandboxRole；SystemLaunch 与 SandboxLaunch 各自封闭，没有公共角色联合类型。活进程不改变角色、所有者或配置。

```mermaid
flowchart LR
    Sup["Supervisor"] --> DB[("rosetta.db<br/>分类型进程与角色表")]
    Sup --> S["容器 sentry"]
    Sup --> P["全局 probe 操作"]
    S <-->|"LISAFS"| G["gofer"]
    S <-->|"原 systrap + native D-Bus"| E["executor"]
    S --> Pool["本容器 stub 空闲池<br/>上限 1，仍占 Sandbox 组件"]
    Pool --> E
    E --> Guest["guest 负载"]
    S -->|"本容器缓存元数据"| DB
    S -->|"树外扩展：file_inodes + file_xattrs"| DB
```

外部 XML/配置与载荷由[统一 ResourceManager / Resources 抽象](assets-layout.md)供给：上层只按资源名读取，Go mobile assets 与 standalone embed 的选择隐藏在初始化和私有后端中。

缓存配置同步的目标已通过 [review](cache-configuration-review.md)：a64shim 首次调用 `Ledger` 获取完整账本，Sentry 后续调用 a64shim 的 `CacheUpdated` 只发增量；内容加载/保存使用 `Load/Store`，复用 native D-Bus；配置不由 Load 携带。Sentry 通过[统一 ExecutorControl](executor-control.md)对象调用 Tgkill、DeliverMappingFd、CacheUpdated，三个方法共用对象路径与接口。具体方法参数见[接口文档](cache-dbus-protocol.md)；实现与唯一 XML 将按目标接口统一更新。

运行资源的供给见 [assets-only 方案](runtime-assets.md)。取消 rootfs overlay 不取消独立资源 tmpfs。

```mermaid
flowchart LR
    Mobile["Go mobile assets"] --> R["统一 Resources / ResourceManager"]
    Embed["standalone go:embed"] --> R
    R --> Loader["Runtime：内存 blob / 独立 tmpfs<br/>装载后只读"]
    R --> XML["Cache Server：内存 XML"]
    Loader --> Sys["本容器 guest sysfs<br/>预先准备 kernel/x64loader 节点"]
    Sys --> V["guest VFS<br/>整棵 assets 树单点只读挂载"]
    G["Gofer 原 rootfs / 无 COW"] --> V
    V --> End["资源随 Kernel 释放"]
```

静态资源集中在 /sys/kernel/x64loader，保留 assets 原目录结构与 box64 文件名。Box64 派生缓存 /var/cache/x64loader 是普通 rootfs 路径，不挂专用 tmpfs、不特殊创建或设置权限。

| 归属 | 规则 |
|---|---|
| sentry | 一个容器的内核、执行池、缓存及虚拟文件元数据所有者 |
| gofer / executor | 固定属于一个 sentry；容器从该 sentry 推导 |
| probe | Supervisor 的一个全局操作，无容器；完成后退出 |
| 空闲 executor | 保持原 SandboxId、sentry、共享区、线程与 D-Bus；仅同容器再用 |
| Android 组件 | System/Sandbox 分别分配；只有原实例死亡后才可再次分配 |

Room/sqlite-framework 与 Go 共享 rosetta.db；部署卸载重装，从空库开始，无迁移。缓存、原 systrap 和已有宿主兼容边界保留；TTY 降级暂不实施。
