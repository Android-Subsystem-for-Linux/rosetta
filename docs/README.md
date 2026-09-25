# 文档索引

- [迁移与验收](migration.md)：工程边界、构建和 arm64 baseline 标准。
- [平台兼容边界](platform-compatibility.md)：systrap 与 Android worker 的已验证差异和待决问题。
- [原生 seccomp 可行性](seccomp-feasibility.md)：前台 Service 实测及 TPIDR_EL0 待决边界。
- [Stalker 入口验证](stalker-entry.md)：完整现场、缓存、异常与中断探针。
- [worker 出生与会合](spawn.md)：Kotlin 槽位与 Go/Rust 进程身份的边界。
- [文件描述符传递](fd-transfer.md)：控制 RPC 与有序映射通道。
- [注册与发现](registration-discovery.md)：成员流、编排者更替和容器状态。
- [OCI 容器接入](oci.md)：标准配置与 gateway 控制面。
- [sentry 内核装配](kernel-boot.md)：gVisor Kernel、gofer 和 OCI 生命周期。
