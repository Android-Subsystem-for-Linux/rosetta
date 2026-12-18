# Rosetta

![Rosetta · Android Subsystem for Linux](https://raw.githubusercontent.com/Android-Subsystem-for-Linux/.github/main/profile/assets/rosetta.jpg)

**Rosetta（Android Subsystem for Linux，ASL）在普通 Android 应用进程中运行 arm64 和 x86_64 Linux 程序、桌面图形与音频，无需 root 或硬件虚拟化。** 随附的 App 在手机上运行 Docker Engine 和 Arcane 容器管理界面，并提供原生虚拟显示（DRM/KMS）/GPU/硬解视频窗口（支持运行完整 Linux Wayland 桌面）与 PulseAudio/Oboe 音频输出。你可以直接在手机上拉取镜像、管理容器、运行 Linux 桌面和查看日志，也可以在 macOS、Linux 或 Windows 主机上用标准 Docker CLI 和 Compose 操作同一台手机上的引擎。

## 在手机上开始

1. 准备一台 **arm64、Android 10.0（API 29）或以上、系统页大小为 4 KiB** 的设备。在 macOS 或 Linux 上按构建指南准备 Android SDK/NDK、Bazel 与子模块，运行 `bazel run --config=local //tools/device -- install` 编译并安装 Debug APK（或先 `bazel build //app:rosetta_debug` 再用 adb 安装 `bazel-bin/app/outputs/apk/debug/rosetta-debug.apk`）。[构建环境](docs/development/building.md) · [检查设备与安装](docs/guide/running.md#需要什么)
2. 打开 Rosetta。App 连接本机引擎，按需从 APK 导入内置的 Arcane 管理界面镜像，启动它并自动登录。已有同版本镜像时直接复用。首页列出的 `rosetta-ui` 就是提供当前管理界面的容器。[App 与启动过程](docs/architecture/app-ui.md)
3. 在「镜像」中拉取自己的镜像，在「容器」中创建并打开容器。容器详情提供状态、日志、终端与图形显示入口（启用 `dev.asl.display=true` 时可在内置显示窗口直接交互，启用 `dev.asl.audio=true` 时自动接通音频）。从菜单可以进入 Compose 项目、数据卷和网络。点引擎状态栏的「Rosetta」可查看本机引擎信息、配置镜像源和诊断连通性。

## 在主机上使用 Docker

连接启用了 USB 调试的手机，用 `adb devices` 查看序列号并将它赋给 `ANDROID_SERIAL`。在仓库根目录运行以下命令，让 `devtools docker` 保持前台运行。`devtools` 是单一跨平台（macOS / Linux / Windows，x86_64 + aarch64）Fat APE 可执行文件，通过 adb 将手机的 Docker API 接到名为 `asl` 的 Docker context。

```sh
bazel run --config=local //devtools/cli:devtools -- docker
```

另开一个终端。下面两条命令分别列出手机上的容器，并在手机上运行一个用完即删除的 Alpine 容器。

```sh
docker --context asl ps
docker --context asl run --rm alpine uname -m
```

已有 Compose 文件时，在项目目录运行 `docker --context asl compose up -d`。其中 bind mount 的源路径由手机上的引擎解析。如果你需要直接运行自己的 Linux 根文件系统和 OCI bundle，使用 `devtools runsc`。[Docker API 接入](docs/subsystems/engine/overview.md#docker-api) · [运行指南](docs/guide/running.md)

## 容器如何执行

```mermaid
flowchart TB
    WebView["Android WebView"] -->|"127.0.0.1:3552"| Arcane["Arcane 管理容器"]
    Arcane -->|"docker.sock"| Engine["engine Employee<br/>dockerd + containerd"]
    CLI["主机 Docker CLI / Compose"] -->|"devtools docker + adb"| Engine
    Engine -->|"创建容器 task"| Sentry["Sentry · gVisor 用户态内核"]
    Sentry <-->|"系统调用与执行上下文"| Executor["executor<br/>shim 指令翻译"]
    Sentry --> Files["decorfs<br/>文件与元数据"]
    Sentry -.->|"KMS / evdev / GPU / 视频"| Display["display Employee<br/>呈现与硬解"]
    Sentry -.->|"PulseAudio UDS"| Audio["audio Employee<br/>PulseAudio + Oboe"]
```

Boss 管理 Android Employee 进程树。常驻的 `engine` 与 `audio` 工种分别提供 Docker/containerd 容器引擎与全局 PulseAudio/Oboe 混音服务；每个容器 task 由一个 `sentry` 提供 Linux 内核语义，按需派生 `executor`（Rust DBT 执行端 `shim`）与 `display`（虚拟 DRM/KMS、`evdev` 输入、Kumquat GPU、`MediaCodec` 硬解与 `ASurfaceControl` 呈现）。`arm64` Linux 程序直接进入 `shim`；`x86_64` 程序先经 `xta64`（基于 Box64 的 ELF 装载与库适配）装载，x64 指令同样由 `shim` 翻译为 A64。[总体架构](docs/architecture/overview.md) · [容器引擎](docs/subsystems/engine/overview.md) · [x64 兼容层](docs/subsystems/execution/x64-compat.md)

Employee 使用同一个 Android 应用 UID，共享应用权限。在决定运行哪些镜像时，应把容器内的原生代码与应用数据放在同一个信任边界内。[安全模型](docs/architecture/security.md)

## 能力与文档

| 我想了解 | 入口 |
|---|---|
| 我的工作负载能否运行，有哪些已知限制？ | [内核能力](docs/subsystems/kernel/capabilities.md) · [容器网络与端口发布](docs/subsystems/kernel/network.md) · [ARM64 与 x64 验收结果](docs/results/acceptance.md) |
| 普通程序和文件操作的实际成本如何？ | [程序性能](docs/results/shim.md) · [文件系统性能](docs/results/filesystem.md) |
| Linux 桌面图形、硬件解码与音频的架构和开销如何？ | [图形与媒体架构](docs/subsystems/media/architecture.md) · [Wayland](docs/subsystems/media/wayland.md) · [渲染栈](docs/subsystems/media/rendering.md) · [硬件视频解码](docs/subsystems/media/video.md) · [音频系统](docs/subsystems/media/audio.md) · [图形与桌面性能](docs/results/graphics-and-desktop.md) · [音频性能](docs/results/audio.md) |
| 怎样排查故障或参与开发？ | [常见问题](docs/guide/troubleshooting.md) · [模块职责](docs/architecture/modules.md) · [测试方法](docs/testing/overview.md) · [六层文档目录](docs/README.md) |

## 许可证与协作

本仓库以 [GPL-3.0](LICENSE) 发布。第三方组件保留各自的许可证与版权头。贡献范围、提交和代码规则见 [AGENTS.md](AGENTS.md)。
