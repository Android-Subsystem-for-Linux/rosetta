# [![Rosetta · Android Subsystem for Linux](docs/assets/rosetta.webp)](docs/README.md)

<p align="center">
  <a href="https://github.com/Android-Subsystem-for-Linux/rosetta/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Android-Subsystem-for-Linux/rosetta/ci.yml?branch=main&style=flat-square&logo=githubactions&logoColor=white&label=CI" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0%20%2B%20%C2%A77-2563EB?style=flat-square" alt="AGPL-3.0 附带 §7 例外"></a>
  <img src="https://img.shields.io/badge/Android-minSdk%2029%20%C2%B7%20targetSdk%2037-3DDC84?style=flat-square&logo=android&logoColor=black" alt="Android minSdk 29 targetSdk 37">
  <img src="https://img.shields.io/badge/零%20Root-免%20ADB%20%C2%B7%20不受幻影进程限制-0F172A?style=flat-square" alt="零 Root 免 ADB 不受幻影进程杀手限制">
  <a href="docs/README.md"><img src="https://img.shields.io/badge/docs-62%20篇工程文档-C93474?style=flat-square" alt="62 篇工程文档"></a>
</p>

<p align="center">
  <a href="README.md">English</a> &nbsp;·&nbsp; <strong>简体中文</strong>
</p>

**在普通现代 Android 应用（`minSdk 29`、`targetSdk 37`）里直接运行未修改的 `arm64`、`x86`、`x86_64` Linux 容器、完整硬件加速的 Wayland 桌面和原生 ARM64 Wine 程序——无需 Root、无需 KVM、手机端免 ADB，也不用开开发者模式「停用子进程限制」，彻底避开 Android 幻影进程杀手。**

[工作原理](#工作原理) · [快速上手](#快速上手) · [方案对比](#与其他-android-linux-方案对比) · [核心能力](#核心能力) · [能力与基准](#能力与真机基准) · [已知边界](#已知边界) · [看板娘](docs/assets/mascot.md) · [完整文档](docs/README.md)

[![Rosetta 系统架构：SupervisorService 编排核心执行进程树（engine、sentry、executor），通过 platform/asl 共享内存协作，并按需拉起硬件虚拟化动态分包](docs/assets/architecture-zh.svg)](docs/assets/architecture-zh.svg)

## 工作原理

- **进程池 + 内存内动态翻译（避开 W^X 与幻影进程杀手）**：Android 10+ 禁止从应用可写目录调用 `execve()`，Android 12+ 会杀掉超过 32 个的无托管后台子进程（幻影进程杀手）。为此，Rosetta 把所有工作进程放进 512 槽位的系统托管 `Service` 进程池（`:employee0..511`），全程不调用宿主 `execve()`。容器内的指令由用 Rust 编写的单层动态二进制翻译器 `shim`（DBT，配备 64 MiB 稀疏 L1 Arena 与 `SHC3` 持久缓存）在内存中直接翻译为 A64 机器码，统一覆盖 `arm64`、Linux `x86`/`x86_64`（借助 Box64/Box32）和原生 ARM64 Wine 10/11（ARM64EC/WoW64 PE DLL）。
- **用户态 Linux 内核（`Sentry`）与存储（`decorfs`）**：每个容器都运行独立的 gVisor `Sentry` 用户态内核，同进程内置 `decorfs` 存储层（`AFS2`/`AFM2` v3 256 桶元数据 + `Exclusive` VFS 缓存）、`/dev/ntsync`、直接透传且不中转的 `usbdevfs`，以及直接从 APK 映射的 16 KiB 无压缩 EROFS 只读镜像。在 16 KiB 页大小的 Android 内核设备上，三层[子页虚拟化](docs/subsystems/execution/subpage-virtualization.md)让标准 4 KiB Linux 与 Wine 程序无需修改就能正常运行。
- **10 类 SPI Employee 与 14 模块动态分包**：唯一的 `:supervisor` 进程统一编排 `engine`（内置 `dockerd` + 嵌入式 `containerd` + BuildKit + 扁平 L2 网桥）、`sentry`、`executor`，以及 7 个按需加载的硬件扩展分包（含 3 个纯原生 Vulkan 驱动分包和 2 个厂商 NPU 分包）与 `split_devtools`。管理面板由独立的 `:webui` 进程提供，仅监听本地随机端口并通过 256-bit `rosetta_gate` Cookie 供 App 内置 WebView 访问。
- **单一来源跨语言契约（`contracts/`）**：所有跨语言边界都在 `contracts/` 里维护唯一一份契约定义——Kotlin 之间用 `@BinderService` 协程 RPC 和无中心 Broker 的 `BinderDiscovery`；Kotlin 与 Go 之间用双动作 `gobind`（JNA + KotlinPoet）；Kotlin 与 Rust 之间用 `UniFFI 0.33`；Sentry 与 Executor 之间用 `IExecutor` NDK Binder 配合 `platform/asl` 共享内存门铃；非实时硬件扩展之间则用无需常驻守护进程的点对点 D-Bus（`zbus` ↔ `godbus`，支持 `SCM_RIGHTS` 传递文件描述符）。
- **选型对比与安全边界**：与其他 4 类方案的详细对比见下方[与其他 Android Linux 方案对比](#与其他-android-linux-方案对比)，功能边界见[已知边界](#已知边界)和[总体架构 — 已知限制](docs/architecture/overview.md#已知限制)。所有 Employee 进程共用普通应用 UID，只对 `a64-exec-*` 执行线程安装了轻量 seccomp 规则，**请只运行可信镜像**（详见[安全模型](docs/architecture/security.md)）。

## 快速上手

需要 **arm64、Android 10（API 29）及以上**设备（原生兼容 4 KiB 与 16 KiB 内核）。

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git && cd rosetta
bazel run --config=local //tests/device -- install --serial "$DEVICE_SERIAL"
```

打开手机 **Rosetta** 即可拉取镜像、运行容器、切换硬件扩展并打开全屏虚拟显示器——**手机端独立使用免 ADB、免开发者选项**。

*可选*：直接从已安装的 APK 中提取跨平台 **Cosmopolitan Fat APE** 工具（同一文件支持 macOS / Linux / Windows，x86_64 + aarch64），就可以在电脑上用原版 `docker --context asl` 操控手机：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/host/devtools > devtools
chmod +x devtools && ./devtools --device "$DEVICE_SERIAL" docker
```

```sh
docker --context asl run --rm --platform linux/amd64 alpine uname -m
docker --context asl build -t rosetta-phosh:trixie tests/images/desktop/phosh
docker --context asl run -d --name rosetta-desktop rosetta-phosh:trixie
./devtools --device "$DEVICE_SERIAL" display open rosetta-desktop
```

详见[运行指南](docs/guide/running.md)、[权威 `dev.asl.*` 标签字典](docs/guide/labels.md)、[`devtools runsc` 与 OCI](docs/guide/cli-and-oci.md)与[排查问题](docs/guide/troubleshooting.md)。

## 与其他 Android Linux 方案对比

| 维度 | **Rosetta（ASL）** | **[Oronix](https://github.com/qrzbing/oronix)** | **[Droidspaces](https://github.com/ravindu644/Droidspaces-OSS)** | **[Termux](https://github.com/termux/termux-app) / [`proot`](https://github.com/proot-me/proot) / [Winlator](https://github.com/brunodev85/winlator) / [DroidDesk](https://github.com/orailnoor/DroidDesk)** | **[Android Linux Terminal (AVF)](https://source.android.com/docs/core/virtualization)** |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **前置要求与 SDK** | **零 Root、零 KVM、手机端免 ADB/开发者选项**；现代 `minSdk 29` · `targetSdk 37`（4 KiB / 16 KiB 内核） | 免 Root、免 VM（Android 10+，`arm64-v8a`）；Android 12+ 建议通过 ADB/设置解除幻影进程限制 | **必须 Root**（KernelSU / Magisk / APatch）+ **开启命名空间/cgroup 的定制内核** | 免 Root；Android 12+ 需开发者选项/ADB 解除 32 进程限制；为绕过 Android 10+ W^X（`execve` 禁令）通常将 `targetSdk` 锁死在 `≤ 28` | 免 Root；仅限支持 **pKVM** 的设备（Pixel 及部分 Android 15+ 机型） |
| **执行引擎与进程模型** | 用户态 Linux 内核（gVisor `Sentry`）+ 用 Rust 编写的内存内单层动态二进制翻译器（DBT，`shim`），运行在 AMS 托管 `Service` 进程池（`:employee0..511`，零宿主 `execve`，**天生免疫幻影进程杀手**） | 进程内 `janux`（`seccomp-bpf` + `SIGSYS` + 用户态 `exec`）；热路径 syscall 直通宿主内核（比 `proot` 快 6–30×） | 原生宿主内核容器（PID/Mount/Net/IPC/UTS/User 命名空间 + cgroup v1/v2）；独立于 App 生命周期运行 | 原生 Bionic（`Termux`）或基于 `ptrace` 的 `proot` 拦截；直接 `fork()`/`execve()` 无托管子进程 | 硬件级 **pKVM** 虚拟机内运行完整独立 Linux 客体内核 |
| **容器引擎、Init 与生态** | 内嵌 **`dockerd` + `containerd` + BuildKit** + `runsc` OCI、命名空间、cgroup、`/dev/ntsync`、热快照与宿主原生 WebUI | 共享 `/nix` 多实例生态 + Nix Store 与预设；无内核容器、不支持 `systemd`、Docker 或 `/dev/fuse` | 完整发行版（Ubuntu/Debian/Arch/Alpine/NixOS/OpenWrt），原生 **`systemd`/OpenRC（PID 1）** 与嵌套 Docker/Podman | `pkg`/`apt`、`proot` 发行版 rootfs 或 Wine 容器；无法运行真实 Docker Engine 与内核命名空间 | 完整 Debian 虚拟机，原生支持真内核、`systemd`、Docker 与 FUSE |
| **跨架构与 Windows 兼容** | 内置**单层 `shim`（A64/x86/x64）**，通过 `/dev/xta64` 统一驱动 Linux Box64/Box32 与原生 ARM64 Wine 10/11（ARM64EC/WoW64）；`containerd` 原生支持多架构 | ARM64 原生；通过 Nix 预设可选叠加 Box64 + Wine + DXVK | 按宿主架构原生运行（无内置指令集翻译）；ARM 跑 x86 需容器内自装 Box64/QEMU | ARM64 原生；Winlator 集成 Box64/FEX + Wine 运行 Windows 应用与游戏 | ARM64 客体内核；x86 需在客体内借助 `binfmt`/Box64/QEMU |
| **图形显示与 GPU 加速** | **独占虚拟 DRM/KMS（`/dev/dri/card0`）** + Tier 1 HWC 硬件直扫运行未修改 Phosh/Plasma/GNOME；原厂 GLES 3.2 & Vulkan 1.1–1.4 + MobileGlues GL 4.0 / Zink GL 4.6 + 内置 Turnip/PanVK/RADV | **宿主内置 Wayland 与 Rootless X11**（单应用原生安卓窗口、分屏、拖放、压感笔、外接 4K、VR 串流）；Turnip（Adreno）与实验性 Mali PanVK + Zink（其余设备退回 CPU 渲染） | 核心无头；桌面依赖外部 [Zygone](https://github.com/ravindu644/zygone)（Root 模块）、Anland 或 `Termux:X11`，配合原生 `/dev` GPU / VirGL / Turnip | 外接 [`Termux:X11`](https://github.com/termux/termux-x11) / VNC / 内置 X11 服务；依工具使用 VirGL / Turnip / Vortek | 早期图形显示 / `virgl` 虚拟化 |
| **网络与外设虚拟化** | 扁平 L2 网桥、NAT、端口发布、多网络路由绑定，以及**完全基于公开 SDK** 实现的 USB（`usbdevfs`）、蓝牙（BlueZ）、vTPM 2.0、V4L2/VA-API 硬编解码、CameraX、Oboe 音频与 KServe v2 NPU | 共享宿主网络；PulseAudio↔AAudio（含麦）、震动手柄、数位笔压感、KeyBridge 与原生文件选择器 | 真内核网络命名空间（NAT / OpenWrt 网关 / Macvlan）+ 一键直通宿主真实 `/dev`（USB、块设备、GPU） | 共享宿主网络；通过 `Termux:API` / PulseAudio / 配套工具接入，缺乏内核级外设虚拟化 | 虚拟机虚拟化网络与存储；宿主外设直通能力有限 |
| **性能特征与取舍** | **99.3% 原生 GPU**、**96.2% 原生 SciMark2**、**1.34× 原版 Box64 CoreMark**；系统调用与 `fork` 开销高于原生（来自 Sentry IPC 和 AMS 进程池） | **~1.4 MB APK** 带来近原生 CPU/I/O 热路径；因共享 `seccomp` 过滤器，浏览器/Electron 默认 `--no-sandbox`，GPU 加速依赖 Turnip/PanVK | **100% 原生速度**（~450 KB 静态二进制，150–750 ms 启动，杀 App 不掉线）；默认特权容器（可选 `userns`），Root + 刷内核门槛高 | 原生 Bionic 零开销（`Termux`），`proot` 下 `ptrace` I/O 开销大；CLI 与 Windows 游戏生态成熟 | 最强硬件级 VM 隔离与真内核；存在 VM 内存/启动开销且支持机型较窄 |

## 核心能力

<table>
<tr>
<td width="50%" valign="top">
<a href="docs/assets/showcase/docker-remote.webp"><img src="docs/assets/showcase/docker-remote.webp" alt="宿主机 Docker CLI 与 Compose 远程操控手机容器及内置 WebUI 面板"></a>
<h3>Docker Engine 与宿主机 CLI</h3>
手机端内置 <code>dockerd</code>、<code>containerd</code>、BuildKit 和扁平 L2 虚拟网桥，并自带本地管理界面（<code>:webui</code>）；电脑端只要提取一个跨平台 Fat APE 工具，就能直接用原版 <code>docker --context asl</code> 和 Compose 操控手机。
<p><a href="docs/subsystems/engine/overview.md">容器引擎</a> · <a href="docs/architecture/app-ui.md">App 与 WebUI</a> · <a href="docs/subsystems/devtools/overview.md">DevTools CLI</a></p>
</td>
<td width="50%" valign="top">
<a href="docs/assets/showcase/multi-isa.webp"><img src="docs/assets/showcase/multi-isa.webp" alt="用 Rust 编写的单层动态二进制翻译器 shim 实测 ARM64 SciMark2 达原生 96.2%、CoreMark 达原生 92.2%，x86_64 CoreMark 比原版 Box64 快 1.34 倍"></a>
<h3>用 Rust 编写的单层动态二进制翻译器</h3>
用 Rust 自研的即时编译器（JIT，<code>shim</code>）把 <code>arm64</code> ELF、Linux <code>x86</code>/<code>x86_64</code>（Box64/Box32）和原生 ARM64 Wine 10/11（ARM64EC / WoW64）单层直接翻译为 A64 机器码，避免双重翻译损耗，并配有 <code>SHC3</code> L2 持久代码缓存。
<p><a href="docs/subsystems/execution/overview.md">shim 执行端</a> · <a href="docs/subsystems/execution/x64-compat.md">x86 / x64 兼容层</a> · <a href="docs/subsystems/execution/wine-compat.md">Wine 仿真器</a></p>
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/assets/showcase/desktop-gpu.webp"><img src="docs/assets/showcase/desktop-gpu.webp" alt="独占虚拟 DRM/KMS 与 Tier 1 HWC 直扫运行三大原生桌面及 99% 原生 GPU 基准"></a>
<h3>原生 Linux 桌面与 99% 原生 GPU</h3>
通过独占虚拟 DRM/KMS（<code>/dev/dri/card0</code>）、<code>evdev</code> 输入和 Tier 1 HWC 硬件直扫，直接运行未修改的 Phosh、Plasma Mobile 和 GNOME 48.7 桌面。支持 Vulkan 1.1–1.4、GLES 3.2、MobileGlues GL 4.0、Mesa Zink GL 4.6、外接屏 <code>Presentation</code> + OLED 伴侣触控板，以及内置或自定义 Vulkan 驱动注入（Turnip / PanVK / RADV）。
<p><a href="docs/subsystems/graphics/architecture.md">图形架构</a> · <a href="docs/subsystems/graphics/input-and-external.md">输入与外接屏</a> · <a href="docs/subsystems/graphics/desktop-integration.md">桌面集成</a> · <a href="docs/subsystems/graphics/rendering.md">渲染栈</a></p>
</td>
<td valign="top">
<a href="docs/assets/showcase/hardware-io.webp"><img src="docs/assets/showcase/hardware-io.webp" alt="基于公开 Android SDK 实现的零 Root USB、蓝牙、vTPM 2.0、硬编解码、摄像头与音频虚拟化"></a>
<h3>零 Root 全栈硬件虚拟化</h3>
所有外设完全基于公开 Android API 实现——不需 Root、不需 Shizuku，也不用私有 <code>@hide</code> 接口。提供直接透传、不中转的 <code>usbdevfs</code> USB 设备、BlueZ LGPL <code>AF_BLUETOOTH</code>、TEE 加密 vTPM 2.0、171 FPS V4L2/VA-API 硬解、CameraX <code>/dev/video*</code> 以及 AAudio MMAP 低延迟音频。
<p><a href="docs/subsystems/devices/usb.md">USB</a> · <a href="docs/subsystems/devices/bluetooth.md">蓝牙</a> · <a href="docs/subsystems/devices/tpm.md">vTPM 2.0</a> · <a href="docs/subsystems/media/codec.md">编解码</a> · <a href="docs/subsystems/media/camera.md">摄像头</a> · <a href="docs/subsystems/media/audio.md">音频</a></p>
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/assets/showcase/npu-inference.webp"><img src="docs/assets/showcase/npu-inference.webp" alt="KServe v2 与 NVIDIA Triton gRPC 宿主 NPU 加速推理，支持 ONNX Runtime、高通 QNN、联发科 NeuroPilot 与 /dev/shm 零拷贝"></a>
<h3>宿主 NPU 与 KServe v2 加速推理</h3>
容器内可直接用原版 NVIDIA Triton 客户端连接 <code>/mnt/asl/run/inference/grpc.sock</code>，调用宿主 ONNX Runtime、NNAPI、高通 QNN（Hexagon HTP）和联发科 NeuroPilot，并通过 <code>/dev/shm</code> 实现防 <code>SIGBUS</code> 的零拷贝张量传输。
<p><a href="docs/subsystems/inference/overview.md">宿主加速推理</a> · <a href="LICENSE-EXCEPTION">AGPL §7 厂商库例外</a></p>
</td>
<td valign="top">
<a href="docs/assets/showcase/conformance-net.webp"><img src="docs/assets/showcase/conformance-net.webp" alt="255/259 gVisor ARM64 系统调用、34/34 Box64 官方套件、13.59 Gbps 宿主网络与 581 ns decorfs stat"></a>
<h3>Linux ABI 验收、高速网络与 <code>decorfs</code></h3>
通过 255/259 项 gVisor 上游 ARM64 系统调用测试目标（共 14,231 个用例）与 34/34 项 Box64 官方套件。实测 13.59 Gbps 宿主 TCP、7.12 Gbps NAT、3.95 Gbps 零重传 L2 网桥，以及 581 ns 缓存 POSIX <code>stat</code>。
<p><a href="docs/results/acceptance.md">验收结果</a> · <a href="docs/subsystems/kernel/network.md">容器网络</a> · <a href="docs/subsystems/decorfs/overview.md">decorfs</a></p>
</td>
</tr>
</table>

### 更多工作流

- **原生 ARM64 Wine 10/11** — 在 `/mnt/asl/opt/xta64/wine/` 内置不依赖 CRT 的轻量 PE 仿真 DLL（`asl.xtajit64.dll` ARM64EC 与 `asl.xtajit.dll` WoW64），配合 `/dev/ntsync` 在单一 `shim` 上直接运行 Windows x86/x64 程序，见 [Wine 仿真器](docs/subsystems/execution/wine-compat.md)。
- **运行中快照与恢复（Checkpoint / Restore）** — 可以保存正在运行的容器状态（支持 `--leave-running` 不停机快照，以及 TEE 加密的 vTPM 2.0 状态），并在新的 Sentry 进程中恢复，见 [Checkpoint 与 Restore](docs/subsystems/kernel/checkpoint.md)。
- **脱离 Docker 直接运行 OCI（`devtools runsc`）** — 直接驱动自备的 rootfs 目录，见 [`devtools runsc` 与 OCI](docs/guide/cli-and-oci.md)。
- **宿主系统集成** — 按标签指定容器出口网络（`dev.asl.network.bind`）、只读共享系统字体（`dev.asl.fonts`）以及自动热更新 Android CA 根证书（`dev.asl.ca-certs`）。

## 能力与真机基准

所有宿主硬件扩展默认关闭，需要时通过标准 OCI 标签（`dev.asl.*`）开启，完整取值与前提条件见[权威 `dev.asl.*` 标签字典](docs/guide/labels.md)：

| 分类 | 标签（`dev.asl.*`） | 容器内暴露能力 |
| :--- | :--- | :--- |
| **显示与 GPU** | `graphics`、`graphics.vulkan-driver` | 独占 DRM/KMS（`/dev/dri/card0`）、`/dev/input/event0..6`、Vulkan 1.1–1.4（含 Turnip / PanVK / RADV）、GLES 3.2、GL 4.0/4.6、外接 `Presentation` 与 OLED 触控板/手写板 |
| **音频、编解码与摄像头** | `audio`、`codec`、`camera` | PulseAudio（`asl_output`/`asl_input`）、V4L2/VA-API `/dev/video32..33`、CameraX `/dev/video0..N`（CPU/AHB 零拷贝） |
| **硬件外设** | `bluetooth`、`usb`、`tpm`、`tpm.name` | BlueZ LGPL `AF_BLUETOOTH`（`hci0`）、直接透传（不中转）的 `/dev/bus/usb/*`、TEE 加密 vTPM 2.0（`/dev/tpm{0,rm0}`） |
| **NPU 与宿主集成** | `inference`、`fonts`、`ca-certs`、`network.bind`、`allow-suid` | KServe v2 / Triton gRPC + `/dev/shm` 零拷贝（ORT / NNAPI / QNN HTP / NeuroPilot）、系统/宿主字体、热更新 CA 根证书、多网络路由与免密 `sudo` |

核心实测数据采自 **Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14）** 的 `release` 产物：计算基准使用双核 Cortex-A78 独立 Hosted 路径；GPU、桌面与网络使用 `rosetta-release.apk`；音频测自 Honor YAL-AL10（`release`）；视频硬解测自 Qualcomm Venus（`debug`）。

### 计算与多架构二进制翻译（`shim`）

| 基准项目 | A64 原生 | `shim` A64 | 原版 Box64 | `shim` x64 | `shim` A64 / 原生 | `shim` x64 / Box64 |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **CoreMark**（iterations/s ↑） | 17,677 | **16,296** | 9,056 | **12,164** | **92.2%** | **1.34×** |
| **SciMark2**（MFlops ↑） | 1,765 | **1,698** | 1,075 | **1,092** | **96.2%** | **1.02×** |
| **7-Zip `b`**（MIPS ↑） | 3,003 | **2,610** | 2,263 | **2,214** | **86.9%** | **0.98×** |
| **SQLite `speedtest1`**（秒 ↓） | 5.28 s | **8.38 s** | 10.86 s | **11.12 s** | **63.0%** | **0.98×** |

完整系统调用、库调用与 PMU 归因见 [shim.md](docs/results/shim.md)。

### GPU、桌面、媒体、网络、存储与一致性

| 负载场景 | 原生 / 基线 | Rosetta 实测 | 相对原生 / 收益 | 完整报告 |
| :--- | ---: | ---: | :--- | :--- |
| **GFXBench 5.0 Aztec Ruins**（ES 3.2 & Vulkan，1080p/1440p） | 18.49 / 6.81 / 19.56 / 7.11 | **18.49 / 6.77 / 19.32 / 7.04 FPS** | **99.3% 几何均值** | [gpu.md](docs/results/gpu.md) |
| **`vkmark` 800×600 / 1080×1920**（Vulkan，全 13 场景） | 4,776 / 1,587 | **4,729 / 1,491** | **99.0% / 94.0%** | [gpu.md](docs/results/gpu.md) |
| **Phosh / Plasma Mobile / GNOME 48.7**（120 Hz） | Tier 1 HWC `DEVICE` | **106.2 FPS** 拖拽 · **0 ms** 静置 | **+0 KiB** 显存泄漏（4 应用 240 s 长稳） | [desktop.md](docs/results/desktop.md) |
| **硬件视频编解码与音频**（1080p60 · MMAP） | FFmpeg 软解编 / 纯 socket | **171 FPS 解 · 52 FPS 编 · 25.9 ms** | 硬编降 **13–30×** / 音频降 **2.23×** CPU | [codec.md](docs/results/codec.md) · [audio.md](docs/results/audio.md) |
| **TCP 网络与 `decorfs`** | 23.84 Gbps `lo` / 6.6 µs `Shared` | **13.59 / 7.12 / 3.95 Gbps · 581 ns** | 网桥 **0 重传** · `Exclusive` `stat` **11.4×** | [network.md](docs/results/network.md) · [filesystem.md](docs/results/filesystem.md) |
| **ABI 一致性验收**（gVisor ARM64 · Box64） | 上游原版套件 | **255/259**（14,231 测试体）· **34/34** | + 16 KiB 内核与 Wine 11.16 图形 E2E | [acceptance.md](docs/results/acceptance.md) |

## 已知边界

- **同 UID 安全模型** — 所有 Employee 进程共用普通应用 UID，只对 `a64-exec-*` 执行线程安装了轻量 seccomp 拒绝表，请只运行可信镜像，详见[安全模型](docs/architecture/security.md)。
- **内核与地址空间限制** — 容器内虚拟地址窗口上限为 **312 GiB**；不支持 64 KiB 页大小的宿主内核，关闭了 `io_uring` 和 `nftables`，宿主拒绝的终端 ioctl 会直接报错，不做静默降级。
- **快照（Checkpoint）支持范围** — 只支持普通容器，以及只开了 vTPM 的容器；如果开启了显卡、音频、摄像头、蓝牙、USB、推理等其他硬件扩展，或者使用了 `--network host`、多容器共享沙箱，就不支持快照。
- **完整限制清单** — 详见[总体架构 — 已知限制](docs/architecture/overview.md#已知限制)。

## 从源码构建与许可证

全仓统一用 **Bazel 9（Bzlmod + BuildBuddy RBE）** 构建全部 7 种语言；也可以用 **Android Studio** 直接打开仓库根目录，通过轻量 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`）同步代码并委托 Bazel 出包：

```sh
# 构建单体 APK、模块化 Split APK 与 14 模块 Android App Bundle (.aab)
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_release_splits //app:rosetta_release_aab

# 运行全仓库唯一质量门（全 7 种语言单测、Lint、Qodana K2、ELF/APK 审计与目录 DAG 门禁）
bazel test --build_tests_only //...

# 一键格式化全仓源码
bazel run --config=local //bazel/lint:format
```

详见[构建指南](docs/development/building.md)、[质量门禁](docs/development/quality.md)、[AGENTS.md](AGENTS.md) 与位于 [docs/README.md](docs/README.md) 的 **62 篇六层工程文档**。

本仓库以 **[GNU Affero General Public License v3.0（AGPL-3.0）](LICENSE)** 发布，附带面向未修改专有硬件加速运行库的 **[AGPL-3.0 §7 链接例外](LICENSE-EXCEPTION)**（高通 QNN / Hexagon HTP、联发科 NeuroPilot 与厂商 GPU/Vulkan/NPU 用户态驱动）。致谢 [gVisor](https://gvisor.dev/)、[Moby / Docker](https://github.com/moby/moby)、[containerd](https://containerd.io/)、[BuildKit](https://github.com/moby/buildkit)、[Arcane](https://github.com/getarcaneapp/arcane)（`app/webui` 上游 BSD-3-Clause）、[Box64](https://github.com/ptitSeb/box64)、[gfxstream](https://android.googlesource.com/platform/hardware/google/gfxstream)、[MobileGlues](https://github.com/MobileGL-Dev/MobileGlues)、[Mesa](https://www.mesa3d.org/)、[PulseAudio](https://www.freedesktop.org/wiki/Software/PulseAudio/)、[Oboe](https://github.com/google/oboe)、[BlueZ](https://www.bluez.org/)、[libtpms](https://github.com/stefanberger/libtpms)、[ONNX Runtime](https://onnxruntime.ai/) 与 [Cosmopolitan](https://github.com/jart/cosmopolitan)。
