# Rosetta

Rosetta 的目标是在 Android Service 工作进程中运行 arm64 Linux 程序，由 gVisor sentry 提供系统调用和内核语义。`core` 以 gVisor 上游 systrap 的 arm64 实现为起点，`a64shim` 使用 Frida Gum Stalker 拦截客体的 `svc` 指令。

工程仍在迁移中。最终验收以 arm64 gVisor baseline 为准：既有 253 个目标中，通过数不少于 184，且没有非预期失败。构建成功或单次系统调用探针通过，都不等于达到 baseline。

参见[架构说明](docs/architecture.md)和[迁移验收](docs/migration.md)。
