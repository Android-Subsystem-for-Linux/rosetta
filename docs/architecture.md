# 架构说明

## 进程与模块

Android 应用连接 gateway 服务。每个执行工作单元由独立的 Android Service 进程承载。`workers` 管理 Service 生命周期、槽位和 Android API；`core` 管理 gVisor sentry 与进程控制。Kratos 承载进程间控制消息。共享内存与映射文件描述符通过 Unix 域套接字传递，文件描述符使用 `SCM_RIGHTS`。

最终只构建一个 Go 共享库 `libgojni.so`。Go 仅通过 `a64shim` 的稳定 C ABI 调用原生能力。Frida Gum、客体原生执行和直接 C 调用均归 `a64shim`。Rust 与 C 的 FFI 分别收敛到 `cbinding` 和 `binding`。

## systrap 对接边界

`core/pkg/sentry/platform/systrap` 保存上游 arm64 构建闭包，作为改造起点。跑通 baseline 后，平台目录改名为 `core/pkg/sentry/platform/rosetta`。改造保留 gVisor 的 syscall message、队列、共享上下文和寄存器协议。Android Service 工作进程代替原版通过 `clone` 创建的 stub 进程；Stalker 代替 seccomp/SIGSYS 拦截客体系统调用。

这项替换包含两条通道：

1. 客体执行 `svc` 时，工作进程将 arm64 寄存器状态送到 sentry，并恢复模拟后的结果。
2. sentry 请求工作进程执行宿主内存操作，例如 `mmap`、`munmap` 和 `mprotect`。

Stalker 只负责指令拦截。原版 systrap 的地址空间初始化、stub 宿主调用执行器、缺页与故障传递、线程调度以及隔离机制，都需要在工作进程和 shim 中逐项落实。当前优先级是兼容性与 baseline 通过数。

## 代码归属

gVisor fork 只保存必要的接入接口和独立平台补丁。`binfmt` 与 `xattr` 的具体实现位于 `third_party/gvisor` 之外。第三方仓库固定在选定的上游 release 节点；本次迁移不向远端推送。

`rose` 和 `x64loader` 暂作保留目录。本阶段只构建 arm64。
