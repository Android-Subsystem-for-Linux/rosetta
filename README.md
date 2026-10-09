# Rosetta

在Android AMS管理的普通Worker进程中运行arm64 Linux容器。两层架构：Supervisor使用Kotlin/Room统一管理Worker，Worker按出生配置装载sentry、gofer或executor，后续可接入GPU。角色通过AutoService注册的RoleFactory自动接入；Factory按需创建带Context的Role，不强制Room；活进程角色和归属固定，组件池上限512。

executor使用纯Rust DBT；仅a64-exec执行线程采用性能优先的轻量seccomp，冲突时安全让步，接受普通应用UID带来的安全性下降。动态内存直接使用memfd，缓存内容使用sealed memfd；无probe或普通文件降级。

- [目标方案 · review](docs/target-review.md)
- [两层架构图](docs/target-architecture.md)与[完整实施计划](docs/architecture-review.md)
- [Role框架](docs/worker-role-framework.md)与[启动](docs/process-roles.md)、[Worker记录](docs/process-records.md)
- [AIDL方法](docs/aidl-architecture.md)与[完整类型](docs/aidl-types.md)
- [执行线程安全](docs/executor-security.md)、[内存文件](docs/memory-files.md)
- [资源抽象](docs/assets-layout.md)、[x64loader assets-only](docs/runtime-assets.md)
- [全部目标文档](docs/README.md)

原systrap与LISAFS协议保留；Sentry管理native D-Bus缓存与宿主文件虚拟元数据。assets只进入内存/独立只读guest tmpfs，绝不复制为宿主资源文件。

卸载重装，从空数据开始，无迁移。review后实施，整体完成后统一差分、性能和baseline验收，至少229/255、历史通过项逐项零回退；x64需明确授权。
