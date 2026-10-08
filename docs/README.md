# 最新目标架构 · 文档目录

本轮 review 入口：[一次性总稿](target-review.md)。总体导航：[三层架构图](target-architecture.md) → [实施计划](architecture-review.md)。进程角色、资源、文件元数据扩展与[普通文件命名残留处理](memory-file-cleanup-review.md)均已通过 review。新架构卸载重装，不做迁移。

```mermaid
flowchart TB
    T["目标架构"] --> P["进程 / 角色 / 数据 / 生命周期"]
    T --> A["AIDL / 能力 / 共享FD"]
    T --> E["DBT / 一致性 / 优化"]
    T --> C["缓存协议 / FD / 存储"]
    P --> V["实施 / 删除清单 / 验收"]
    A --> V
    E --> V
    C --> V
```

| 主题 | 唯一职责与页面 |
|---|---|
| 总体架构 | [三层图](target-architecture.md)、[角色与启动类型](process-roles.md) |
| 管理/存储 | [Supervisor两条管理链](supervisor-kotlin.md)、[进程与角色表](process-records.md)、[共享Room数据库](supervisor-database.md) |
| 生死与stub | [启动/恢复/删除](process-lifecycle.md)、[executor复用与空闲回收](executor-reuse.md) |
| AIDL/能力 | [接口方向与方法](aidl-architecture.md)、[参数/返回类型](aidl-types.md)、[身份边界](process-boundaries.md) |
| 共享FD | [一次性probe](startup-memory.md)、[各类内存文件与降级](memory-files.md)、[命名残留专项 review](memory-file-cleanup-review.md)、[原映射FD协议](mapping-fd.md) |
| DBT | [执行/调度](dbt-execution.md)、[一致性/发布](dbt-consistency.md)、[优化/性能目标](dbt-optimization.md)、[指令翻译优化](dbt-translation-review.md)、[源码与汇编证据](dbt-translation-sources.md) |
| executor 原生控制 | [统一对象/接口与三个方法](executor-control.md)、[映射交付顺序](mapping-fd.md) |
| 缓存 | [D-Bus契约](cache-dbus-protocol.md)、[Ledger/CacheUpdated 配置同步与 Load/Store 内容（已批准）](cache-configuration-review.md)、[XML assets 供给](assets-layout.md)、[FD生命周期](cache-fd.md)、[存储/schema](cache-storage.md) |
| 外部资源 | [统一 Resources / ResourceManager / XML / 文本配置](assets-layout.md)，运行时 API 读取，不内联 Go |
| 运行资源 | [x64loader assets-only 供给 / 只读 tmpfs / 测试冲突](runtime-assets.md)，统一纳入本轮总 review，不作为其他重构的附带变更 |
| 宿主适配 | [statx/membarrier/I/O](host-compatibility.md)、[systrap接入约束](systrap-audit.md) |
| Guest 身份 / 宿主文件统一元数据 | [review 入口](guest-identity-review.md)、[xattr/ACL/UID/GID/mode](file-metadata-design.md)、[同库 schema](file-metadata-storage.md)、[树外扩展/钩子](file-metadata-extension.md)、[生命周期](file-metadata-lifecycle.md)、[实施/验收](file-metadata-implementation.md)；Sentry 直连 DB，LISAFS 保持上游；可选钩子按已批准总 review 实施 |
| 工程/验收 | [模块布局](module-layout.md)、[代码质量](code-quality.md)、[删除清单](cleanup-files.md)、[实施顺序](implementation-review.md)、[验收](acceptance.md) |
| 源码依据 | [固定参考源码](cache-source-study.md)、[外挂元数据与 inode 生命周期](file-metadata-source-study.md) |

目标边界统一为：System仅sentry/gofer/未来gpu，Sandbox仅executor/probe；原systrap；缓存按容器隔离；空闲stub上限1；TTY降级暂不做；48TiB MapFixed暂不支持；io_uring/nftables不启用。历史diff和运行结果存审计/测试产物目录，不放在目标方案正文。
