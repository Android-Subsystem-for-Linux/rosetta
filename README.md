# Rosetta

在 Android AMS 管理的普通 Worker 进程中运行 arm64 Linux 容器。Supervisor 使用 Kotlin/Room 统一管理 Worker；sentry、gofer、executor 等固定角色通过 RoleFactory 接入，executor 使用纯 Rust DBT。

- [文档目录](docs/README.md)
- [总体架构与约束](docs/architecture/overview.md)
- [开发交付](docs/development/delivery.md)、[质量检查](docs/development/quality.md)与[验收](docs/development/validation.md)

资源来源、安全边界、协议和部署规则统一维护在对应架构契约中。
