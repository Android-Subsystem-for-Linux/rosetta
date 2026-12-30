# [![Rosetta · Android Subsystem for Linux](docs/assets/rosetta.webp)](docs/README.md)

<p align="center">
  <a href="https://github.com/Android-Subsystem-for-Linux/rosetta/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Android-Subsystem-for-Linux/rosetta/ci.yml?branch=main&style=flat-square&logo=githubactions&logoColor=white&label=CI" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0%20%2B%20%C2%A77-2563EB?style=flat-square" alt="AGPL-3.0 附带 §7 例外"></a>
  <img src="https://img.shields.io/badge/Android-minSdk%2029%20%C2%B7%20targetSdk%2037-3DDC84?style=flat-square&logo=android&logoColor=black" alt="Android minSdk 29 targetSdk 37">
  <img src="https://img.shields.io/badge/零%20Root-免%20ADB%20%C2%B7%20不受幻影进程限制-0F172A?style=flat-square" alt="零 Root 免 ADB 不受幻影进程杀手限制">
  <a href="docs/README.md"><img src="https://img.shields.io/badge/docs-63%20篇工程文档-C93474?style=flat-square" alt="63 篇工程文档"></a>
</p>

<p align="center">
  <a href="README.md">English</a> &nbsp;·&nbsp; <strong>简体中文</strong>
</p>

**在普通现代 Android 应用（`minSdk 29`、`targetSdk 37`）内运行未修改的 `arm64`、`x86`、`x86_64` Linux 容器、完整硬件加速 Wayland 桌面与原生 ARM64 Wine 载荷 —— 零 Root、零 KVM、免 ADB、免开发者模式「停用子进程限制」，彻底免疫 Android 幻影进程杀手。**

[工作原理](#工作原理) · [快速上手](#快速上手) · [核心能力](#核心能力) · [能力与基准](#能力与真机基准) · [已知边界](#已知边界) · [方案对比](docs/architecture/comparison.md) · [看板娘](docs/assets/mascot.md) · [完整文档](docs/README.md)

[![Rosetta 系统架构：SupervisorService 编排核心执行进程树（engine、sentry、executor）经 platform/asl 共享内存协作，并按需拉起硬件虚拟化动态分包](docs/assets/architecture-zh.svg)](docs/assets/architecture-zh.svg)

## 工作原理

- **DBT + AMS Service 进程池（免幻影进程查杀）**：Android 10+ 禁止可写目录 `execve()`，Android 12+ 查杀超 32 个无托管子进程。Rosetta 将全部工作端运行在 512 槽位 AMS 托管 `Service` 进程池（`:employee0..511`）中，由单层 Rust DBT（`shim`，64 MiB 稀疏 L1 Arena + `SHC3` 持久缓存）在内存内直接将 `arm64`、Linux `x86`/`x86_64`（Box64/Box32）与原生 ARM64 Wine 10/11（ARM64EC/WoW64 PE DLL）翻译为 A64，零宿主 `execve()`。
- **用户态 Linux 内核（`Sentry`）与存储（`decorfs`）**：每容器运行独立 gVisor `Sentry`，集成同进程 `decorfs`（`AFS2`/`AFM2` v3 256 桶 + `Exclusive` VFS 缓存）、内置 `/dev/ntsync`、零中转 `usbdevfs` 与 APK 内直映 16 KiB 无压缩 EROFS。16 KiB 内核设备上由三层[子页虚拟化](docs/subsystems/execution/subpage-virtualization.md)透明兼容标准 4 KiB Linux 与 Wine 程序。
- **10 类 SPI 角色与 14 模块动态分包**：单一 `:supervisor` 编排 `engine`（`dockerd` + embedded `containerd` + BuildKit + 扁平 L2 网桥）、`sentry`、`executor` 与 7 项按需硬件扩展分包（含 3 个纯原生 Vulkan 驱动分包与 2 个厂商 NPU 分包）及 `split_devtools`；独立 `:webui` 进程经随机回环端口与 256-bit `rosetta_gate` Cookie 为内置 WebView 提供管理面板。
- **选型对比与安全边界**：与其他 4 类方案详细对比见[方案对比](docs/architecture/comparison.md)，边界见[已知边界](#已知边界)与[总体架构 — 已知限制](docs/architecture/overview.md#已知限制)。全部 Employee 共用普通应用 UID（仅 `a64-exec-*` 装轻量 seccomp），**请仅运行可信镜像**（见[安全模型](docs/architecture/security.md)）。

## 快速上手

需要 **arm64、Android 10（API 29）及以上**设备（原生兼容 4 KiB 与 16 KiB 内核）。

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git && cd rosetta
bazel run --config=local //tests/device -- install --serial "$DEVICE_SERIAL"
```

打开手机 **Rosetta** 即可拉取镜像、运行容器、切换硬件扩展并打开全屏虚拟显示器——**手机端独立使用免 ADB、免开发者选项**。

*可选*：从已安装 APK 直接提取跨平台 **Cosmopolitan Fat APE**（macOS / Linux / Windows，x86_64 + aarch64），在电脑端用原版 `docker --context asl` 操控手机：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/host/devtools > devtools
chmod +x devtools && ./devtools --device "$DEVICE_SERIAL" docker
```

```sh
docker --context asl run --rm --platform linux/amd64 alpine uname -m
docker --context asl build -t rosetta-phosh:trixie tests/desktop/phosh
docker --context asl run -d --name rosetta-desktop rosetta-phosh:trixie
./devtools --device "$DEVICE_SERIAL" display open rosetta-desktop
```

详见[运行指南](docs/guide/running.md)、[权威 `dev.asl.*` 标签字典](docs/guide/labels.md)、[`devtools runsc` 与 OCI](docs/guide/cli-and-oci.md)与[排查问题](docs/guide/troubleshooting.md)。

## 核心能力

<table>
<tr>
<td width="50%" valign="top">
<a href="docs/assets/showcase/docker-remote.webp"><img src="docs/assets/showcase/docker-remote.webp" alt="宿主机 Docker CLI 与 Compose 远程操控手机容器及内置 WebUI 面板"></a>
<h3>Docker Engine 与宿主机 CLI</h3>
手机端内嵌 <code>dockerd</code>、<code>containerd</code>、BuildKit 与扁平 L2 虚拟网桥并自带宿主原生 WebUI（<code>:webui</code>）；电脑端经单一跨平台 Fat APE 即可用原版 <code>docker --context asl</code> 与 Compose 操控手机。
<p><a href="docs/subsystems/engine/overview.md">容器引擎</a> · <a href="docs/architecture/app-ui.md">App 与 WebUI</a> · <a href="docs/subsystems/devtools/overview.md">DevTools CLI</a></p>
</td>
<td width="50%" valign="top">
<a href="docs/assets/showcase/multi-isa.webp"><img src="docs/assets/showcase/multi-isa.webp" alt="单层 Rust DBT shim 实测 ARM64 SciMark2 96.2%、CoreMark 92.2% 原生速度，x86_64 CoreMark 快过原版 Box64 1.34 倍"></a>
<h3>单层多架构 Rust 动态翻译</h3>
自研 Rust JIT（<code>shim</code>）将 <code>arm64</code> ELF、Linux <code>x86</code>/<code>x86_64</code>（Box64/Box32）与原生 ARM64 Wine 10/11（ARM64EC / WoW64）单层直译为 A64，零双重翻译并配备 <code>SHC3</code> L2 持久代码缓存。
<p><a href="docs/subsystems/execution/overview.md">shim 执行端</a> · <a href="docs/subsystems/execution/x64-compat.md">x86 / x64 兼容层</a> · <a href="docs/subsystems/execution/wine-compat.md">Wine 仿真器</a></p>
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/assets/showcase/desktop-gpu.webp"><img src="docs/assets/showcase/desktop-gpu.webp" alt="独占虚拟 DRM/KMS 与 Tier 1 HWC 直扫运行三大原生桌面及 99% 原生 GPU 基准"></a>
<h3>原生 Linux 桌面与 99% 原生 GPU</h3>
独占虚拟 DRM/KMS（<code>/dev/dri/card0</code>）、<code>evdev</code> 与 Tier 1 HWC 直扫运行未修改 Phosh、Plasma Mobile 与 GNOME 48.7；提供 Vulkan 1.1–1.4、GLES 3.2、MobileGlues GL 4.0、Mesa Zink GL 4.6、外接 <code>Presentation</code> + OLED 伴侣及内置/自定义 Vulkan 驱动注入（Turnip / PanVK / RADV）。
<p><a href="docs/subsystems/graphics/architecture.md">图形架构</a> · <a href="docs/subsystems/graphics/input-and-external.md">输入与外接屏</a> · <a href="docs/subsystems/graphics/desktop-integration.md">桌面集成</a> · <a href="docs/subsystems/graphics/rendering.md">渲染栈</a></p>
</td>
<td valign="top">
<a href="docs/assets/showcase/hardware-io.webp"><img src="docs/assets/showcase/hardware-io.webp" alt="基于公开 Android SDK 实现的零 Root USB、蓝牙、vTPM 2.0、硬编解码、摄像头与音频虚拟化"></a>
<h3>零 Root 全栈硬件虚拟化</h3>
全部外设严格基于公开 Android API 实现 —— 零 Root、零 Shizuku、零 <code>@hide</code>。提供零中转 <code>usbdevfs</code> USB 直通、BlueZ LGPL <code>AF_BLUETOOTH</code>、TEE 加密 vTPM 2.0、171 FPS V4L2/VA-API 硬解、CameraX <code>/dev/video*</code> 与 AAudio MMAP 音频。
<p><a href="docs/subsystems/devices/usb.md">USB</a> · <a href="docs/subsystems/devices/bluetooth.md">蓝牙</a> · <a href="docs/subsystems/devices/tpm.md">vTPM 2.0</a> · <a href="docs/subsystems/media/codec.md">编解码</a> · <a href="docs/subsystems/media/camera.md">摄像头</a> · <a href="docs/subsystems/media/audio.md">音频</a></p>
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/assets/showcase/npu-inference.webp"><img src="docs/assets/showcase/npu-inference.webp" alt="KServe v2 与 NVIDIA Triton gRPC 宿主 NPU 加速推理，支持 ONNX Runtime、高通 QNN、联发科 NeuroPilot 与 /dev/shm 零拷贝"></a>
<h3>宿主 NPU 与 KServe v2 加速推理</h3>
容器内直接用原版 Triton 客户端连接 <code>/mnt/asl/run/inference/grpc.sock</code>，直调宿主 ONNX Runtime、NNAPI、高通 QNN（Hexagon HTP）与联发科 NeuroPilot，并经 <code>/dev/shm</code> 实现防 <code>SIGBUS</code> 零拷贝张量传输。
<p><a href="docs/subsystems/inference/overview.md">宿主加速推理</a> · <a href="LICENSE-EXCEPTION">AGPL §7 厂商库例外</a></p>
</td>
<td valign="top">
<a href="docs/assets/showcase/conformance-net.webp"><img src="docs/assets/showcase/conformance-net.webp" alt="255/259 gVisor ARM64 系统调用、34/34 Box64 官方套件、13.59 Gbps 宿主网络与 581 ns decorfs stat"></a>
<h3>Linux ABI 验收、高速网络与 <code>decorfs</code></h3>
通过 255/259 项 gVisor 上游 ARM64 系统调用目标（14,231 测试体）与 34/34 项 Box64 官方套件。实测 13.59 Gbps 宿主 TCP、7.12 Gbps NAT、3.95 Gbps 零重传 L2 网桥，以及 581 ns 缓存 POSIX <code>stat</code>。
<p><a href="docs/results/acceptance.md">验收结果</a> · <a href="docs/subsystems/kernel/network.md">容器网络</a> · <a href="docs/subsystems/decorfs/overview.md">decorfs</a></p>
</td>
</tr>
</table>

### 更多工作流

- **原生 ARM64 Wine 10/11** — 在 `/mnt/asl/opt/xta64/wine/` 内置无 CRT 薄 PE 仿真 DLL（`asl.xtajit64.dll` ARM64EC 与 `asl.xtajit.dll` WoW64）并配合 `/dev/ntsync`，在单一 `shim` 上直接运行 Windows x86/x64 载荷，见 [Wine 仿真器](docs/subsystems/execution/wine-compat.md)。
- **热 Checkpoint 与 Restore** — 支持保存运行中容器（含 `--leave-running` 与 TEE 加密 vTPM 2.0 状态）并在新 Sentry 中恢复，见 [Checkpoint 与 Restore](docs/subsystems/kernel/checkpoint.md)。
- **脱离 Docker 直接运行 OCI（`devtools runsc`）** — 直接驱动自备 rootfs，见 [`devtools runsc` 与 OCI](docs/guide/cli-and-oci.md)。
- **宿主生态投影** — 按标签绑定容器出口网络（`dev.asl.network.bind`）、只读共享系统字体（`dev.asl.fonts`）与原子热更新 Android CA 根证书（`dev.asl.ca-certs`）。

## 能力与真机基准

所有宿主硬件扩展默认关闭，通过标准 OCI 标签（`dev.asl.*`）按需开启，完整取值与前提见[权威 `dev.asl.*` 标签字典](docs/guide/labels.md)：

| 分类 | 标签（`dev.asl.*`） | 容器内暴露能力 |
| :--- | :--- | :--- |
| **显示与 GPU** | `graphics`、`graphics.vulkan-driver` | 独占 DRM/KMS（`/dev/dri/card0`）、`/dev/input/event0..6`、Vulkan 1.1–1.4（含 Turnip / PanVK / RADV）、GLES 3.2、GL 4.0/4.6、外接 `Presentation` 与 OLED 触控板/手写板 |
| **音频、编解码与摄像头** | `audio`、`codec`、`camera` | PulseAudio（`asl_output`/`asl_input`）、V4L2/VA-API `/dev/video32..33`、CameraX `/dev/video0..N`（CPU/AHB 零拷贝） |
| **硬件外设** | `bluetooth`、`usb`、`tpm`、`tpm.name` | BlueZ LGPL `AF_BLUETOOTH`（`hci0`）、零中转 `/dev/bus/usb/*`、TEE 加密 vTPM 2.0（`/dev/tpm{0,rm0}`） |
| **NPU 与宿主集成** | `inference`、`fonts`、`ca-certs`、`network.bind`、`allow-suid` | KServe v2 / Triton gRPC + `/dev/shm` 零拷贝（ORT / NNAPI / QNN HTP / NeuroPilot）、系统/宿主字体、热更新 CA 根证书、多网络路由与免密 `sudo` |

核心实测采自 **Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14）** `release` 产物（计算采自双核 Cortex-A78 独立 Hosted 路径；GPU/桌面/网络采自 `rosetta-release.apk`；音频采自 Honor YAL-AL10 `release`；视频硬解采自 Qualcomm Venus `debug`）：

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

- **同 UID 安全模型** — 全部 Employee 共用应用 UID；仅 `a64-exec-*` 线程安装轻量 seccomp 拒绝表，请仅运行可信镜像，见[安全模型](docs/architecture/security.md)。
- **内核与 Checkpoint 范围** — 客体虚拟地址窗口上限 **312 GiB**（不支持 64 KiB 宿主页内核，关闭 `io_uring`/`nftables`，不做 TTY 降级）；开启非 TPM 硬件扩展、`--network host` 或多容器沙箱时不支持 checkpoint。
- **完整限制清单** — 详见[总体架构 — 已知限制](docs/architecture/overview.md#已知限制)。

## 从源码构建与许可证

全仓采用单一 **Bazel 9（Bzlmod + BuildBuddy RBE）** 构建全部 7 种语言；用 **Android Studio** 直接打开仓库根目录即可经薄 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`）同步并委托 Bazel 出包：

```sh
# 构建单体 APK、模块化 Split APK 与 14 模块 Android App Bundle (.aab)
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_release_splits //app:rosetta_release_aab

# 运行全仓库唯一质量门（全 7 种语言单测、Lint、Qodana K2、ELF/APK 审计与目录 DAG 门禁）
bazel test --build_tests_only //...

# 一键格式化全仓源码
bazel run --config=local //bazel/lint:format
```

详见[构建指南](docs/development/building.md)、[质量门禁](docs/development/quality.md)、[AGENTS.md](AGENTS.md) 与位于 [docs/README.md](docs/README.md) 的 **63 篇六层工程文档**。

本仓库以 **[GNU Affero General Public License v3.0（AGPL-3.0）](LICENSE)** 发布，附带面向未修改专有硬件加速运行库的 **[AGPL-3.0 §7 链接例外](LICENSE-EXCEPTION)**（高通 QNN / Hexagon HTP、联发科 NeuroPilot 与厂商 GPU/Vulkan/NPU 用户态驱动）。致谢 [gVisor](https://gvisor.dev/)、[Moby / Docker](https://github.com/moby/moby)、[containerd](https://containerd.io/)、[BuildKit](https://github.com/moby/buildkit)、[Arcane](https://github.com/getarcaneapp/arcane)（`app/webui` 上游 BSD-3-Clause）、[Box64](https://github.com/ptitSeb/box64)、[gfxstream](https://android.googlesource.com/platform/hardware/google/gfxstream)、[MobileGlues](https://github.com/MobileGL-Dev/MobileGlues)、[Mesa](https://www.mesa3d.org/)、[PulseAudio](https://www.freedesktop.org/wiki/Software/PulseAudio/)、[Oboe](https://github.com/google/oboe)、[BlueZ](https://www.bluez.org/)、[libtpms](https://github.com/stefanberger/libtpms)、[ONNX Runtime](https://onnxruntime.ai/) 与 [Cosmopolitan](https://github.com/jart/cosmopolitan)。
