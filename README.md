# Rosetta

![Rosetta · Android Subsystem for Linux](https://raw.githubusercontent.com/Android-Subsystem-for-Linux/.github/main/profile/assets/rosetta.jpg)

**Rosetta（Android Subsystem for Linux，ASL）在普通 Android 应用进程内运行 `arm64`、`x86` 与 `x86_64` Linux 程序以及原生 ARM64 Wine 仿真载荷，无需 root 或硬件虚拟化。** 它在手机上集成了 Docker Engine 与 Arcane 管理界面，并按需提供桌面图形、全双工音频、硬件编解码、摄像头、虚拟蓝牙、USB 原始设备直通、vTPM 2.0 与 KServe v2 加速推理。你可以在手机上直接管理容器，或在 macOS、Linux、Windows 主机上使用标准 Docker CLI 与 Compose 远程操控。

## 在手机上开始

1. 准备一台 **arm64、Android 10.0（API 29）或以上、系统页大小为 4 KiB** 的设备。按构建指南配好工具链后，运行 `bazel run --config=local //tests/device -- install` 即可编译并安装 Debug APK。也可以先 `bazel build //app:rosetta_debug`，再用 adb 安装 `bazel-bin/app/outputs/apk/debug/rosetta-debug.apk`。[构建环境](docs/development/building.md) · [检查设备与安装](docs/guide/running.md#需要什么)
2. 打开 Rosetta。App 自动连接本机引擎，按需从 APK 导入内置的 Arcane 管理界面镜像，启动它并自动登录。已有同版本镜像时直接复用；首页列出的 `rosetta-ui` 即提供当前管理界面的容器。[App 与启动过程](docs/architecture/app-ui.md)
3. 在「镜像」中拉取镜像，在「容器」中创建并管理容器。容器面板提供 `graphics`、`audio`、`codec`、`camera` 四个硬件开关。其余 `dev.asl.*` 标签（如 `bluetooth`、`usb`、`tpm`、`inference`、`fonts`、`ca-certs`、`network.bind`、`allow-suid`）通过 CLI 或 Compose 设置。点状态栏「Rosetta」可查看引擎信息、配置镜像源和诊断连通性。[容器能力开关](docs/guide/running.md#容器能力开关devasl-标签)

## 在主机上使用 Docker

连接启用了 USB 调试的手机，用 `adb devices` 查看序列号并将它赋给 `ANDROID_SERIAL`。在仓库根目录运行以下命令，让 `devtools docker` 保持前台运行。`devtools` 是跨平台单一 Fat APE 可执行文件（覆盖 macOS / Linux / Windows 及 x86_64 / aarch64），通过 adb 将手机的 Docker API 接到名为 `asl` 的 Docker context。

```sh
bazel run --config=local //devtools/python/cli:devtools -- docker
```

另开一个终端，即可列出手机上的容器并运行标准镜像：

```sh
docker --context asl ps
docker --context asl run --rm alpine uname -m
```

已有 Compose 文件时，在项目目录运行 `docker --context asl compose up -d`，其中 bind mount 的源路径由手机上的引擎解析。如需脱离 Docker 直接运行 Linux rootfs 与 OCI bundle，可使用 `devtools runsc`。[Docker API 接入](docs/subsystems/engine/overview.md#docker-api) · [运行指南](docs/guide/running.md)

## 容器如何执行

```mermaid
flowchart TB
    WebView["Android WebView"] -->|"127.0.0.1:3552"| Arcane["Arcane 管理容器"]
    Arcane -->|"docker.sock"| Engine["engine Employee · 常驻<br/>dockerd + containerd + 扁平网桥"]
    CLI["主机 Docker CLI / Compose"] -->|"devtools docker + adb"| Engine
    Engine -->|"创建容器 task"| Sentry["sentry Employee<br/>gVisor 用户态内核 + decorfs"]
    Sentry <-->|"platform/asl 共享协议区"| Executor["executor Employee<br/>shim 指令翻译 · A64 / x86 / x64"]
    Sentry -.->|"KMS · evdev · GPU"| Graphics["graphics Employee<br/>虚拟图形与呈现"]
    Sentry -.->|"音频 · 硬编解码 · 摄像头"| Media["媒体 Employee · 按需单例<br/>audio · codec · camera"]
    Sentry -.->|"AF_BLUETOOTH · /dev/bus/usb/* · /dev/tpm*"| Devices["外设 Employee<br/>bluetooth · usb · tpm"]
    Sentry -.->|"KServe v2 gRPC · Shm1"| Inference["inference Employee · 按需单例<br/>ONNX Runtime + 厂商 NPU SPI"]
```

Boss 管理 Android Employee 进程树，通过 SPI 承载 **11 类职责清晰的角色**：

- **核心执行**：唯一常驻角色 `engine` 提供 Docker/containerd 引擎与扁平网络交换；每个容器运行独立 `sentry`（gVisor 内核与同进程 `decorfs`），按需派生 `executor`（Rust DBT 执行端 `shim`）。`arm64` 程序直接进入 `shim`。Linux `x86`/`x86_64` 经 `guest/xta64/linux/`（Box64/Box32）、原生 ARM64 Wine 10/11 经 `guest/xta64/wine/` 接入 `/dev/xta64`，全部由 `shim` 单层翻译为 A64。
- **图形与媒体扩展**：按容器派生的 `graphics` 承载虚拟 DRM/KMS、`evdev` 输入、Kumquat GPU 与 `ASurfaceControl` 呈现。按需共享单例 `audio`、`codec` 与 `camera` 分别提供 PulseAudio + Oboe 音频、硬件编解码与 CameraX 采集，并通过持久 AHB 池零拷贝互通。
- **硬件外设与加速推理**：按需共享单例 `bluetooth` 基于公开 Android SDK 虚拟化蓝牙，`usb` 基于公开 `UsbManager` 与内核 `usbdevfs` FD 提供零中转 USB 原始设备直通，按容器派生的 `tpm` 基于 `libtpms` 与 AndroidKeyStore 提供软件 TPM 2.0 及热快照。按需共享单例 `inference` 提供 KServe v2 gRPC 推理服务与 `/dev/shm` 零拷贝张量传输。

[总体架构](docs/architecture/overview.md) · [容器引擎](docs/subsystems/engine/overview.md) · [x86 / x64 兼容层](docs/subsystems/execution/x64-compat.md) · [Wine ARM64EC / WoW64](docs/subsystems/execution/wine-compat.md)

Employee 共用同一个 Android 应用 UID 与应用权限。决定运行哪些镜像时，应将容器内的原生代码与应用数据置于同一信任边界内。[安全模型](docs/architecture/security.md)

## 能力与文档

| 我想了解 | 入口 |
|---|---|
| 怎样上手运行与开启各项容器能力？ | [运行指南](docs/guide/running.md) · [容器能力开关](docs/guide/running.md#容器能力开关devasl-标签) · [常见问题](docs/guide/troubleshooting.md) |
| 我的工作负载能否运行，有哪些已知限制？ | [内核能力](docs/subsystems/kernel/capabilities.md) · [容器网络与端口发布](docs/subsystems/kernel/network.md) · [ARM64 与 x64 验收结果](docs/results/acceptance.md) |
| 普通程序、文件系统与网络的实际开销如何？ | [程序性能](docs/results/shim.md) · [文件系统性能](docs/results/filesystem.md) · [网络性能](docs/results/network.md) |
| x86/x64 Linux 与原生 ARM64 Wine 如何转译？ | [x86 / x86_64 兼容层](docs/subsystems/execution/x64-compat.md) · [Wine ARM64EC / WoW64 仿真器](docs/subsystems/execution/wine-compat.md) · [x86 / x64 前端](docs/subsystems/execution/x64-frontend.md) |
| 图形桌面、硬编解码、摄像头与音频如何设计？ | [图形与显示架构](docs/subsystems/graphics/architecture.md) · [原生桌面](docs/subsystems/graphics/desktop.md) · [渲染栈](docs/subsystems/graphics/rendering.md) · [硬件编解码](docs/subsystems/media/codec.md) · [摄像头](docs/subsystems/media/camera.md) · [音频](docs/subsystems/media/audio.md) |
| 蓝牙、USB 直通、虚拟 TPM 2.0 与宿主加速推理如何工作？ | [虚拟蓝牙](docs/subsystems/devices/bluetooth.md) · [USB 原始设备直通](docs/subsystems/devices/usb.md) · [虚拟 TPM 2.0](docs/subsystems/devices/tpm.md) · [宿主加速推理（KServe v2）](docs/subsystems/inference/overview.md) · [Checkpoint 与 Restore](docs/subsystems/kernel/checkpoint.md) |
| 图形与音频真机实测数据？ | [图形与桌面性能](docs/results/graphics-and-desktop.md) · [音频性能](docs/results/audio.md) |
| 怎样排查故障、构建源码或参与开发？ | [模块职责](docs/architecture/modules.md) · [构建指南](docs/development/building.md) · [测试方法](docs/testing/overview.md) · [六层文档目录](docs/README.md) |

## 许可证与协作

本仓库以 [AGPL-3.0](LICENSE) 发布，并附带面向厂商硬件加速运行库的 [AGPL-3.0 §7 链接例外](LICENSE-EXCEPTION)。第三方组件保留各自的许可证与版权头。贡献范围、提交和代码规则见 [AGENTS.md](AGENTS.md)。
