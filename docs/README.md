# 目标架构 · 文档目录

review入口：[目标总稿](target-review.md)。先看[两层架构图](target-architecture.md)，再看[完整计划](architecture-review.md)。所有页面只描述目标与契约；部署卸载重装，无数据迁移。

```mermaid
flowchart TB
    T["Supervisor / Worker"] --> P["角色 / 管理 / 记录 / 生命周期"]
    T --> A["AIDL / 安全 / memfd"]
    T --> R["资源 / 文件元数据"]
    T --> C["D-Bus / 缓存 / DBT"]
    P --> V["实施 / 清理 / 验收"]
    A --> V
    R --> V
    C --> V
```

| 主题 | 页面 |
|---|---|
| 总体 / 角色扩展 | [架构图](target-architecture.md)、[Role自动接入框架](worker-role-framework.md)、[固定角色启动](process-roles.md)、[模块/KSP](module-layout.md) |
| 管理 / DB | [单条管理链与协程](supervisor-kotlin.md)、[Supervisor出生快照与容器关系](process-records.md)、[共享Room数据库](supervisor-database.md)；Role无存储依赖 |
| 生命周期 / stub | [启动/认养/BOOT_COUNT/删除](process-lifecycle.md)、[原stub池/空闲上限1](executor-reuse.md) |
| AIDL | [接口方向与方法](aidl-architecture.md)、[完整参数/返回类型](aidl-types.md)、[身份与能力](process-boundaries.md) |
| 安全 / 内存 | [执行线程seccomp与已接受风险](executor-security.md)、[直接memfd](memory-files.md)、[映射FD顺序](mapping-fd.md) |
| 原生控制 / 缓存 | [统一ExecutorControl](executor-control.md)、[D-Bus方法与字段](cache-dbus-protocol.md)、[Ledger全量/CacheUpdated增量](cache-configuration-review.md)、[sealed memfd/原FD](cache-fd.md)、[存储/schema](cache-storage.md) |
| DBT | [执行/调度](dbt-execution.md)、[一致性](dbt-consistency.md)、[性能目标](dbt-optimization.md)、[指令优化](dbt-translation-review.md)、[源码机制依据](dbt-translation-sources.md) |
| 静态资源 | [统一Resources/XML/assets/embed](assets-layout.md)、[x64loader只读guest资源tmpfs](runtime-assets.md) |
| 宿主文件元数据 | [总览](guest-identity-review.md)、[行为](file-metadata-design.md)、[同库schema](file-metadata-storage.md)、[可选钩子](file-metadata-extension.md)、[生命周期](file-metadata-lifecycle.md)、[实施/验证](file-metadata-implementation.md) |
| 宿主适配 / 依据 | [Android/Linux统一兼容框架](host-compatibility-framework.md)、[兼容语义](host-compatibility.md)、[openat2参数与路径](openat2-compatibility-review.md)、[systrap约束](systrap-audit.md)、[缓存参考](cache-source-study.md)、[元数据参考](file-metadata-source-study.md) |
| 工程 / 交付 | [实施步骤](implementation-review.md)、[清理](cleanup-files.md)、[代码质量](code-quality.md)、[验收](acceptance.md) |

目标只有Supervisor与普通Worker；Worker角色固定，executor执行线程附加过滤，接受同UID安全性下降。无probe、内存降级、isolated组件或三层管理链；原systrap/LISAFS、按容器缓存与assets-only资源契约保持。

TTY降级暂不做、48TiB MapFixed不支持、io_uring/nftables关闭。完整baseline在整体实现完成后统一执行，arm64优先，x64需明确授权。
