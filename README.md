# Rosetta

![Rosetta · Android Subsystem for Linux](https://raw.githubusercontent.com/Android-Subsystem-for-Linux/.github/main/profile/assets/rosetta.jpg)

**Rosetta（Android Subsystem for Linux，ASL）在普通 Android 应用进程中运行 `arm64` 和 `x86_64` Linux 程序、完整容器引擎、桌面图形、音视频、摄像头、蓝牙与虚拟 TPM 2.0，无需 root 或硬件虚拟化。** 随附的 App 在手机上运行 Docker Engine 和 Arcane 容器管理界面，并提供原生虚拟显示（DRM/KMS）/ GPU 加速窗口、独立硬件视频编解码（VA-API / V4L2 M2M）、摄像头采集、PulseAudio / Oboe 全双工音频（回放与麦克风）、虚拟蓝牙与虚拟 TPM 2.0。你可以直接在手机上拉取镜像、管理容器、运行完整 Linux 桌面和查看日志，也可以在 macOS、Linux 或 Windows 主机上用标准 Docker CLI 和 Compose 操作同一台手机上的引擎。

## 在手机上开始

1. 准备一台 **arm64、Android 10.0（API 29）或以上、系统页大小为 4 KiB** 的设备。在 macOS 或 Linux 上按构建指南准备 Android SDK/NDK、Bazel 与子模块，运行 `bazel run --config=local //tests/device -- install` 编译并安装 Debug APK（或先 `bazel build //app:rosetta_debug` 再用 adb 安装 `bazel-bin/app/outputs/apk/debug/rosetta-debug.apk`）。[构建环境](docs/development/building.md) · [检查设备与安装](docs/guide/running.md#需要什么)
2. 打开 Rosetta。App 连接本机引擎，按需从 APK 导入内置的 Arcane 管理界面镜像，启动它并自动登录。已有同版本镜像时直接复用。首页列出的 `rosetta-ui` 就是提供当前管理界面的容器。[App 与启动过程](docs/architecture/app-ui.md)
3. 在「镜像」中拉取自己的镜像，在「容器」中创建并打开容器。容器详情提供状态、日志、终端与硬件能力开关（通过 `dev.asl.{display,audio,codec,camera,bluetooth,tpm}` 按需开启图形显示、音频、硬编解码、摄像头、蓝牙与 vTPM）。从菜单可以进入 Compose 项目、数据卷和网络；点引擎状态栏的「Rosetta」可查看本机引擎信息、配置镜像源和诊断连通性。

## 在主机上使用 Docker

连接启用了 USB 调试的手机，用 `adb devices` 查看序列号并将它赋给 `ANDROID_SERIAL`。在仓库根目录运行以下命令，让 `devtools docker` 保持前台运行。`devtools` 是单一跨平台（macOS / Linux / Windows，x86_64 + aarch64）Fat APE 可执行文件，通过 adb 将手机的 Docker API 接到名为 `asl` 的 Docker context。

```sh
bazel run --config=local //devtools/python/cli:devtools -- docker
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
    Arcane -->|"docker.sock"| Engine["engine Employee（常驻）<br/>dockerd + containerd + 扁平网桥"]
    CLI["主机 Docker CLI / Compose"] -->|"devtools docker + adb"| Engine
    Engine -->|"创建容器 task"| Sentry["sentry Employee<br/>gVisor 用户态内核 + decorfs"]
    Sentry <-->|"platform/asl 共享协议区"| Executor["executor Employee<br/>shim 指令翻译（A64 / x64）"]
    Sentry -.->|"KMS · evdev · GPU"| Display["display Employee<br/>虚拟显示与呈现"]
    Sentry -.->|"音频 · 硬编解码 · 摄像头"| Media["媒体 Employee<br/>audio · codec · camera"]
    Sentry -.->|"AF_BLUETOOTH · /dev/tpm*"| Devices["外设 Employee<br/>bluetooth · tpm"]
```

Boss 管理 Android Employee 进程树，通过 SPI 承载 9 类职责清晰的角色：

- **核心执行**：常驻 `engine` 提供 Docker/containerd 容器引擎与扁平网络交换；每个容器（或共享网络沙箱）运行独立 `sentry`（gVisor 用户态内核 + 同进程 `decorfs`），按需派生 `executor`（Rust DBT 执行端 `shim`）。`arm64` 程序直接进入 `shim`；`x86_64` 程序先经 `xta64`（基于 Box64 的 ELF 装载与库包装）装载，x64 指令同样由 `shim` 翻译为 A64。
- **显示与媒体扩展**：按容器派生的 `display` 专注虚拟 DRM/KMS、`evdev` 输入、Kumquat GPU 与 `ASurfaceControl` 分层呈现；常驻 `audio` 提供 PulseAudio 17.0 + Oboe 播放与麦克风采集；按需空闲退出的共享单例 `codec` 与 `camera` 分别承载硬件视频编解码与 CameraX 采集，并通过持久 AHB 池跨进程零拷贝互通。
- **硬件外设扩展**：按需共享单例 `bluetooth` 基于公开 Android SDK 提供多容器蓝牙虚拟化；按容器派生的 `tpm` 基于 `libtpms` 与 AndroidKeyStore 提供软件 TPM 2.0 与热快照恢复。

[总体架构](docs/architecture/overview.md) · [容器引擎](docs/subsystems/engine/overview.md) · [x64 兼容层](docs/subsystems/execution/x64-compat.md)

Employee 使用同一个 Android 应用 UID，共享应用权限。在决定运行哪些镜像时，应把容器内的原生代码与应用数据放在同一个信任边界内。[安全模型](docs/architecture/security.md)

## 能力与文档

| 我想了解 | 入口 |
|---|---|
| 怎样上手运行与开启各项容器能力？ | [运行指南](docs/guide/running.md) · [容器能力开关](docs/guide/running.md#容器能力开关devasl-标签) · [常见问题](docs/guide/troubleshooting.md) |
| 我的工作负载能否运行，有哪些已知限制？ | [内核能力](docs/subsystems/kernel/capabilities.md) · [容器网络与端口发布](docs/subsystems/kernel/network.md) · [ARM64 与 x64 验收结果](docs/results/acceptance.md) |
| 普通程序、文件系统与网络的实际开销如何？ | [程序性能](docs/results/shim.md) · [文件系统性能](docs/results/filesystem.md) · [网络性能](docs/results/network.md) |
| 图形桌面、硬编解码、摄像头与音频如何设计？ | [显示架构](docs/subsystems/display/architecture.md) · [原生桌面](docs/subsystems/display/desktop.md) · [渲染栈](docs/subsystems/display/rendering.md) · [硬件编解码](docs/subsystems/media/codec.md) · [摄像头](docs/subsystems/media/camera.md) · [音频](docs/subsystems/media/audio.md) |
| 蓝牙与虚拟 TPM 2.0 如何工作？ | [虚拟蓝牙](docs/subsystems/devices/bluetooth.md) · [虚拟 TPM 2.0](docs/subsystems/devices/tpm.md) · [Checkpoint 与 Restore](docs/subsystems/kernel/checkpoint.md) |
| 图形与音频真机实测数据？ | [图形与桌面性能](docs/results/graphics-and-desktop.md) · [音频性能](docs/results/audio.md) |
| 怎样排查故障、构建源码或参与开发？ | [模块职责](docs/architecture/modules.md) · [构建指南](docs/development/building.md) · [测试方法](docs/testing/overview.md) · [六层文档目录](docs/README.md) |

## 许可证与协作

本仓库以 [AGPL-3.0](LICENSE)（附带面向厂商硬件加速运行库的 [AGPL-3.0 §7 链接例外](LICENSE-EXCEPTION)）发布。第三方组件保留各自的许可证与版权头。贡献范围、提交和代码规则见 [AGENTS.md](AGENTS.md)。
