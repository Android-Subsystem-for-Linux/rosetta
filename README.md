# Rosetta

在 Android 的 AMS Worker Service 原生线程中运行 arm64 Linux 容器。Go/gVisor 提供内核语义,纯 Rust DBT 执行 guest 指令;Kotlin 负责 Android 进程壳、Binder 与重要绑定。

当前正在整体重构。完成前只做编译检查,随后统一执行差分、设备、性能与 baseline 验收:至少 **229/255**,并与留存通过清单逐项比较,零回退。构建成功不能替代运行验收。x64 需用户另行授权。

参见[架构说明](docs/architecture.md)、[重构计划](docs/a64shim-v2-dbt-plan.md)和[迁移验收](docs/migration.md)。
