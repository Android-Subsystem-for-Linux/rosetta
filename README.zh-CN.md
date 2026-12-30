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

[工作原理](#工作原理) · [快速上手](#快速上手) · [能力与基准](#能力与真机基准) · [方案对比](docs/architecture/comparison.md) · [能力标签](docs/guide/labels.md) · [看板娘](docs/assets/mascot.md) · [完整文档](docs/README.md)

[![Rosetta 系统架构：SupervisorService 编排核心执行进程树（engine、sentry、executor）经 platform/asl 共享内存协作，并按需拉起硬件虚拟化动态分包](docs/assets/architecture-zh.svg)](docs/assets/architecture-zh.svg)

## 工作原理

- **DBT + AMS Service 进程池（免幻影进程查杀）**：Android 10+ 禁止可写目录 `execve()`，Android 12+ 查杀超 32 个无托管子进程。Rosetta 将全部工作端运行在 512 槽位 AMS 托管 `Service` 进程池（`:employee0..511`）中，由单层 Rust DBT（`shim`，64 MiB 稀疏 L1 Arena + `SHC3` 持久缓存）在内存内直接将 `arm64`、Linux `x86`/`x86_64`（Box64/Box32）与原生 ARM64 Wine 10/11（ARM64EC/WoW64 PE DLL）翻译为 A64，零宿主 `execve()`。
- **用户态 Linux 内核（`Sentry`）与存储（`decorfs`）**：每容器运行独立 gVisor `Sentry`，集成同进程 `decorfs`（`AFS2`/`AFM2` v3 256 桶 + `Exclusive` VFS 缓存）、内置 `/dev/ntsync`、零中转 `usbdevfs` 与 APK 内直映 16 KiB 无压缩 EROFS。16 KiB 内核设备上由三层[子页虚拟化](docs/subsystems/execution/subpage-virtualization.md)透明兼容标准 4 KiB Linux 与 Wine 程序。
- **10 类 SPI 角色与 14 模块动态分包**：单一 `:supervisor` 编排 `engine`（`dockerd` + embedded `containerd` + BuildKit + 扁平 L2 网桥）、`sentry`、`executor` 与 7 项按需硬件扩展分包（含 3 个纯原生 Vulkan 驱动分包与 2 个厂商 NPU 分包）及 `split_devtools`；独立 `:webui` 进程经随机回环端口与 256-bit `rosetta_gate` Cookie 为内置 WebView 提供管理面板。
- **选型对比与安全边界**：与其他 4 类方案详细对比见[方案对比](docs/architecture/comparison.md)，边界见[已知限制](docs/architecture/overview.md#已知限制)。全部 Employee 共用普通应用 UID（仅 `a64-exec-*` 装轻量 seccomp），**请仅运行可信镜像**（见[安全模型](docs/architecture/security.md)）。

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

## 能力与真机基准

所有宿主硬件扩展默认关闭，通过标准 OCI 标签（`dev.asl.*`）按需开启：

| 分类 | 标签（`dev.asl.*`） | 容器内暴露能力 |
| :--- | :--- | :--- |
| **显示与 GPU** | `graphics`、`graphics.vulkan-driver` | 独占 DRM/KMS（`/dev/dri/card0`）、`/dev/input/event0..6`、Vulkan 1.1–1.4（含 Turnip / PanVK / RADV）、GLES 3.2、GL 4.0/4.6、外接 `Presentation` 与 OLED 触控板/手写板 |
| **音频、编解码与摄像头** | `audio`、`codec`、`camera` | PulseAudio（`asl_output`/`asl_input`）、V4L2/VA-API `/dev/video32..33`、CameraX `/dev/video0..N`（CPU/AHB 零拷贝） |
| **硬件外设** | `bluetooth`、`usb`、`tpm`、`tpm.name` | BlueZ LGPL `AF_BLUETOOTH`（`hci0`）、零中转 `/dev/bus/usb/*`、TEE 加密 vTPM 2.0（`/dev/tpm{0,rm0}`） |
| **NPU 与宿主集成** | `inference`、`fonts`、`ca-certs`、`network.bind`、`allow-suid` | KServe v2 / Triton gRPC + `/dev/shm` 零拷贝（ORT / NNAPI / QNN HTP / NeuroPilot）、系统/宿主字体、热更新 CA 根证书、多网络路由与免密 `sudo` |

核心实测采自 **Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14）** `release` 产物（音频采自 Honor YAL-AL10 `release`；视频硬解采自 Qualcomm Venus `debug`）：

| 负载场景 | 原生 / 基线 | Rosetta 实测 | 相对原生 / 收益 | 完整报告 |
| :--- | ---: | ---: | :--- | :--- |
| **CoreMark / SciMark2**（`shim` A64 对原生） | 17,677 / 1,765 | **16,296 / 1,698** | **92.2% / 96.2%**（`x64` **1.34×** Box64） | [shim.md](docs/results/shim.md) |
| **GFXBench 5.0 Aztec Ruins**（ES 3.2 & Vulkan） | 18.49 / 6.81 / 19.56 / 7.11 | **18.49 / 6.77 / 19.32 / 7.04 FPS** | **99.3% 几何均值**（`vkmark` **99.0%**） | [gpu.md](docs/results/gpu.md) |
| **Phosh / Plasma Mobile / GNOME 48.7**（120 Hz） | Tier 1 HWC `DEVICE` | **106.2 FPS** 拖拽 · **0 ms** 静置 | **+0 KiB** 显存泄漏（4 应用 240 s 长稳） | [desktop.md](docs/results/desktop.md) |
| **硬件视频编解码与音频**（1080p60 · MMAP） | FFmpeg 软解编 / 纯 socket | **171 FPS 解 · 52 FPS 编 · 25.9 ms** | 硬编降 **13–30×** / 音频降 **2.23×** CPU | [codec.md](docs/results/codec.md) · [audio.md](docs/results/audio.md) |
| **TCP 网络与 `decorfs`** | 23.84 Gbps `lo` / 6.6 µs `Shared` | **13.59 / 7.12 / 3.95 Gbps · 581 ns** | 网桥 **0 重传** · `Exclusive` `stat` **11.4×** | [network.md](docs/results/network.md) · [filesystem.md](docs/results/filesystem.md) |
| **ABI 一致性验收**（gVisor ARM64 · Box64） | 上游原版套件 | **255/259**（14,231 测试体）· **34/34** | + 16 KiB 内核与 Wine 11.16 图形 E2E | [acceptance.md](docs/results/acceptance.md) |

## 从源码构建与许可证

全仓采用单一 **Bazel 9（Bzlmod + BuildBuddy RBE）** 构建全部 7 种语言；用 **Android Studio** 直接打开仓库根目录即可经薄 Gradle IDE 桥接壳（`tools/gradle-bridge/`）同步并委托 Bazel 出包：

```sh
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_release_aab
bazel test --build_tests_only //...
```

详见[构建指南](docs/development/building.md)、[质量门禁](docs/development/quality.md)、[AGENTS.md](AGENTS.md) 与 [docs/README.md](docs/README.md)。

本仓库以 **[AGPL-3.0](LICENSE)** 发布，附带面向未修改专有硬件加速运行库的 **[AGPL-3.0 §7 链接例外](LICENSE-EXCEPTION)**（高通 QNN、联发科 NeuroPilot 与厂商 GPU/NPU 驱动）。致谢 gVisor、Moby/containerd/BuildKit、Arcane（`app/webui` 上游 BSD-3-Clause）、Box64、gfxstream、MobileGlues、Mesa、PulseAudio、Oboe、BlueZ、libtpms、ONNX Runtime 与 Cosmopolitan。
