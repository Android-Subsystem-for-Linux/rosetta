# 目标文档

先读 [架构总览](target-architecture.md)，再读 [身份与权限](process-boundaries.md) 和 [AIDL](aidl-architecture.md)。

| 主题 | 页面 |
|---|---|
| 进程职责 | [总览](target-architecture.md) |
| 固定身份、信任与能力 | [身份边界](process-boundaries.md)、[AIDL](aidl-architecture.md) |
| 管理与认养 | [Supervisor](supervisor-kotlin.md)、[生命周期](worker-lifecycle.md) |
| 一次性工具、内存后端 | [内存探测](startup-memory.md) |
| 缓存接口与内容 | [D-Bus](cache-dbus-protocol.md)、[XML](cache-introspection.xml)、[FD](cache-fd.md)、[存储](cache-storage.md) |
| 共享库 | [Room 数据库](supervisor-database.md) |
| 原生执行协议 | [映射 FD](mapping-fd.md)、[DBT](dbt-execution.md)、[systrap 约束](systrap-audit.md) |
| 宿主兼容 | [statx/fstat、membarrier、多段写](host-compatibility.md) |
| 收敛与验收 | [交付要求](implementation-review.md)、[删除范围](cleanup-files.md)、[验收](acceptance.md) |
| 技术依据 | [设计参考](cache-source-study.md)、[原始 systrap 差分](systrap-upstream.diff) |
