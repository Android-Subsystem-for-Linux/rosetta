# Rosetta

在 Android AMS 管理的进程中运行 arm64 Linux 容器：可信 sentry/gVisor 提供内核语义，gofer 提供文件服务，isolated Sandbox 中的纯 Rust DBT 执行 guest，Kotlin Supervisor 管理固定进程身份与生命周期。

SystemService 是可信服务的公共进程壳，角色在启动后固定，覆盖 sentry、gofer 和未来 GPU。MemoryProbe 是独立的一次性 isolated 工具，通过 JNA/libc 验证共享 FD，不加载执行框架。

- [架构总览](docs/target-architecture.md)
- [固定身份与能力边界](docs/process-boundaries.md)
- [AIDL](docs/aidl-architecture.md)
- [一次性探测](docs/startup-memory.md)
- [全部目标文档](docs/README.md)

执行沿用原版 systrap 消息、寄存器、队列与 futex；缓存按容器隔离，使用 native D-Bus。完整验收至少 229/255，原通过项逐项零回退；x64 需要明确授权。
