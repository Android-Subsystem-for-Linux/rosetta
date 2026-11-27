# Rosetta

![Rosetta · Android Subsystem for Linux](https://raw.githubusercontent.com/Android-Subsystem-for-Linux/.github/main/profile/assets/rosetta.jpg)

Rosetta 又称为 ASL（Android Subsystem for Linux），是适用于 Android 的 Linux 子系统，让你在 Android 设备上直接运行 Linux 环境，无需 root 或硬件虚拟化。它面向需要在同一台设备上同时使用 Android 与 Linux 的用户，提供无缝、高效的体验。Rosetta 提供 Linux 容器与指令翻译：支持 arm64 程序，并通过 xta64 兼容层执行 x86_64 程序。具体兼容范围以[能力与限制](docs/architecture/overview.md#已知限制)和[验收结果](docs/results/acceptance.md)为准。

## 从哪里开始

| 你的目标 | 入口 |
|---|---|
| 在设备上运行一个 Linux 程序 | [运行容器](docs/guide/running.md) |
| 处理启动、文件或兼容问题 | [排查问题](docs/guide/troubleshooting.md) |
| 理解进程、文件和指令如何配合 | [总体架构](docs/architecture/overview.md) |
| 编译、集成或修改项目 | [文档目录](docs/README.md) · [构建](docs/development/building.md) |
| 判断正确性和性能是否满足需求 | [验收结果](docs/results/acceptance.md) · [程序性能](docs/results/shim.md) · [文件性能](docs/results/filesystem.md) |

## 工作原理

```mermaid
flowchart LR
    User["你提供的 Linux 程序和文件"] --> Start["App 或 Mac 命令行启动容器"]
    Start --> Kernel["Sentry：处理 Linux 系统调用"]
    Kernel <--> Exec["shim：翻译并执行程序指令"]
    Kernel --> Files["decorfs：访问 Android 上的文件"]
```

容器里的程序称为 **guest**，承载它的 Android 环境称为 **host（宿主）**。Sentry 是 gVisor 提供的用户态 Linux 内核；shim 是本项目的动态二进制翻译器（DBT）。x86_64 程序的装载和库调用由 Box64 的兼容层协助，指令由 shim 执行。

所有 Worker 都是 Android 管理的普通进程，共用应用 UID（系统分配的用户身份）。这个边界决定了[安全模型](docs/architecture/security.md)：容器不是抵御恶意原生代码的独立应用沙箱。

## 当前能确认什么

- 已安装产品的 ARM64 与 x64 测试范围、失败项和产物指纹，统一记录在[验收结果](docs/results/acceptance.md)。测试通过不代表所有 Linux 软件都可运行。
- 运行前先检查[设备和程序要求](docs/guide/running.md#需要什么)。特别注意宿主页大小和 x64 指令支持范围。
- 性能随程序、设备和构建方式变化。结果页分别说明独立执行器和 APK 的测量条件，不把两者混为同一种成绩。

## 许可证与协作

本仓库以 [GPL-3.0](LICENSE) 发布；第三方组件保留各自的许可证与版权头。贡献范围、提交和代码规则见 [AGENTS.md](AGENTS.md)。
