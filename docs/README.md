# 文档索引

- [当前重构计划](a64shim-v2-dbt-plan.md)：纯 Rust DBT、systrap 接缝与统一验收。
- [历史恢复与接续记录](dbt-continuation.md)：原会话备份、当前源码、编译结果及未完成事项。
- [架构说明](architecture.md)：Go、Kotlin、Rust 的职责与进程接线。
- [迁移与验收](migration.md)：工程边界、构建和 arm64 baseline 标准。
- [平台兼容边界](platform-compatibility.md)：systrap 与 Android worker 的已验证差异和待决问题。
- [Gum 历史研究记录](gum-status.md)：原引擎的历史证据,不作为新 DBT 的运行验收。
- [Stalker 入口验证](stalker-entry.md)：完整现场、缓存、异常与中断探针。
- [worker 出生与会合](spawn.md)：Kotlin 槽位与 Go/Rust 进程身份的边界。
- [文件描述符传递](fd-transfer.md)：控制 RPC 与有序映射通道。
- [注册与发现](registration-discovery.md)：成员流、编排者更替和容器状态。
- [OCI 容器接入](oci.md)：标准配置与 gateway 控制面。
- [sentry 内核装配](kernel-boot.md)：gVisor Kernel、gofer 和 OCI 生命周期。

- [DBT 原始需求对账](dbt-requirements.md)：原文来源、后续覆盖、完整范围与完成依据。
