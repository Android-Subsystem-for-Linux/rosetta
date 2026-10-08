# Rosetta

在 Android AMS 管理的进程中运行 arm64 Linux 容器。Supervisor 使用 Kotlin/Room，管理 System 与 Sandbox；System 装载可信 sentry/gofer（后续GPU），Sandbox 装载 executor 或一次性 probe。每个活进程的角色和归属固定。

文档描述目标设计，进程角色计划已通过review，正在实施；[Sentry 文件元数据扩展](docs/guest-identity-review.md)的修订接入方案待review。新架构卸载重装，从空数据开始，不迁移。

- [本轮一次性总 review](docs/target-review.md)
- [架构计划 · review](docs/architecture-review.md)
- [三层架构图](docs/target-architecture.md)
- [进程与角色表](docs/process-records.md)
- [AIDL接口](docs/aidl-architecture.md)与[数据类型](docs/aidl-types.md)
- [共享FD与降级](docs/memory-files.md)
- [外部 XML/配置 · Go mobile assets](docs/assets-layout.md)
- [x64loader 运行资源 · assets-only review](docs/runtime-assets.md)
- [全部目标文档](docs/README.md)

executor 使用纯 Rust DBT，沿用原版 systrap；缓存按容器隔离，使用 native D-Bus。probe 仅JNA/libc，结束后退出。完整验收至少229/255，原通过项逐项零回退；x64需明确授权。
