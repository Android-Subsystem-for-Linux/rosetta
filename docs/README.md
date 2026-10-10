# 文档目录

从[总体架构与约束](architecture/overview.md)开始。各主题只在对应契约中定义参数、schema 和行为；调研及运行证据不混入目标正文。

| 主题 | 查阅入口 |
|---|---|
| 架构 | [总体架构](architecture/overview.md) · [模块与 KSP](architecture/modules.md) · [安全模型](architecture/security.md) |
| Worker | [角色与 Factory](workers/roles.md) · [管理与身份](workers/management.md) · [生命周期](workers/lifecycle.md) · [空闲 stub](workers/executor-pool.md) |
| IPC | [runsc gRPC](ipc/runsc-grpc.md) · [Kotlin ↔ Go 参数边界](ipc/native-bindings.md) · [Executor 引导消息](ipc/executor-bootstrap.md) · [Binder 方法与类型](ipc/binder.md) · [ExecutorControl](ipc/executor-control.md) · [缓存与映射同步边界](ipc/replication.md) · [映射文件与关联参数](ipc/mapping-files.md) |
| 内存与 DBT | [内核装配](runtime/kernel-capabilities.md) · [内存文件](runtime/memory.md) · [执行调度](dbt/execution.md) · [源码一致性](dbt/consistency.md) · [性能目标](dbt/optimization.md) · [指令翻译与依据](dbt/translation.md) · [systrap](dbt/systrap.md) |
| 共享数据库 | [Room、表所有权与 Worker 出生记录](storage/database.md) |
| 缓存 | [D-Bus 完整参数](storage/cache/protocol.md) · [本地账本同步](storage/cache/ledger.md) · [内容与回收](storage/cache/storage.md) · [FD 生命周期](storage/cache/fd.md) |
| 宿主文件元数据 | [身份与权限](storage/metadata/overview.md) · [inode/ACL/xattr 表](storage/metadata/storage.md) · [inode 生命周期与依据](storage/metadata/lifecycle.md) · [树外扩展钩子](storage/metadata/extension.md) |
| 静态资源 | [Resources、APK assets / embed 与只读 guest 挂载](resources/assets.md) |
| 宿主兼容 | [Android/Linux hostcompat](compatibility/host.md) · [openat2](compatibility/openat2.md) |
| 开发验收 | [上游测试接入](development/upstream-tests.md) · [缓存/映射重构与慢项验证 review](development/slow-cases.md) · [Protobuf 生成与实施范围](development/protobuf.md) · [质量门](development/quality.md) · [开发交付与清理](development/delivery.md) · [产品验证与 baseline](development/validation.md) |

构建/测试工具的使用说明保留在代码旁：[上游测试](../tests/upstream/README.md)、[a64bench](../tests/bench/a64bench/README.md)、[FGS 工具](../tests/dbt_fgs_probe/README.md)。仓库协作规则见 [AGENTS.md](../AGENTS.md)。
