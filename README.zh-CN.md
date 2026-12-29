# [![Rosetta · Android Subsystem for Linux](docs/assets/rosetta.webp)](docs/README.md)

<p align="center">
  <a href="https://github.com/Android-Subsystem-for-Linux/rosetta/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Android-Subsystem-for-Linux/rosetta/ci.yml?branch=main&style=flat-square&logo=githubactions&logoColor=white&label=CI" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0%20%2B%20%C2%A77-2563EB?style=flat-square" alt="AGPL-3.0 附带 §7 例外"></a>
  <img src="https://img.shields.io/badge/Android-minSdk%2029%20%C2%B7%20targetSdk%2037-3DDC84?style=flat-square&logo=android&logoColor=black" alt="Android minSdk 29 targetSdk 37">
  <img src="https://img.shields.io/badge/零%20Root-免%20ADB%20%C2%B7%20不受幻影进程限制-0F172A?style=flat-square" alt="零 Root 免 ADB 不受幻影进程杀手限制">
  <a href="docs/README.md"><img src="https://img.shields.io/badge/docs-59%20篇工程文档-C93474?style=flat-square" alt="59 篇工程文档"></a>
</p>

<p align="center">
  <a href="README.md">English</a> &nbsp;·&nbsp; <strong>简体中文</strong>
</p>

**在普通现代 Android 应用（`minSdk 29`、`targetSdk 37`）内运行未修改的 `arm64`、`x86`、`x86_64` Linux 容器、完整硬件加速 Wayland 桌面与原生 ARM64 Wine 载荷 —— 零 Root、零 KVM、免 ADB、免开发者模式「解除子进程限制」，彻底不受 Android 幻影进程杀手（Phantom Process Killer）限制。**

与 [Termux](https://github.com/termux/termux-app)、[Winlator](https://github.com/brunodev85/winlator)、[DroidDesk](https://github.com/orailnoor/DroidDesk) 及 [`proot`](https://github.com/proot-me/proot) 方案的本质区别在于：Rosetta 从不直接 `fork()`/`execve()` 无托管原生子进程，也无需为了绕过 Android 10+ W^X 限制而把 `targetSdk` 锁死在 28。所有容器内核与执行端均作为 Android AMS 正式托管的 `Service` 进程运行（`:employee0..511`），由自研单层 Rust 动态二进制翻译器（`shim`）在内存内直接翻译执行客体 ELF，并结合用户态 Linux 内核（gVisor `Sentry`）与嵌入式 Docker Engine（`dockerd` + `containerd` + BuildKit）。在 Snapdragon 4 Gen 1 真机上，实测达到 GFXBench 5.0 Aztec Ruins **原生 GPU 性能的 99.3%**、SciMark2 **原生 ARM64 的 96.2%**、x86\_64 CoreMark **原版 Box64 的 1.34×**，并以 **106.2 FPS** 流畅驱动未修改的 Phosh、Plasma Mobile 与 GNOME 48 桌面。

[快速上手](#快速上手) · [方案对比](#与其他-android-linux-方案对比) · [核心能力](#核心能力) · [真机基准](#真机基准) · [工作原理](#工作原理) · [能力标签](#能力标签) · [已知边界](#已知边界) · [看板娘](docs/guide/mascot.md) · [完整文档](docs/README.md)

## 快速上手

需要一台 **arm64、Android 10（API 29）及以上、宿主机页大小为 4 KiB 或 16 KiB** 的设备（`adb shell getconf PAGE_SIZE` 须返回 `4096` 或 `16384`；容器内客体页大小固定为 4 KiB）。

递归克隆子模块并通过 Bazel 一键编译安装（工具链与 BuildBuddy RBE 详见[从源码构建](#从源码构建)）：

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git && cd rosetta
bazel run --config=local //tests/device -- install --serial "$DEVICE_SERIAL"
```

打开手机上的 **Rosetta** 即可直接使用——**无需开启开发者模式、无需打开「停用子进程限制」、无需 Shizuku、无需 ADB。** App 会并行启动内置 Docker 引擎与宿主原生 **WebUI**（独立 `:webui` 进程，无需导入容器镜像）并自动免密登录。你可以直接在手机上拉取镜像、创建容器、一键切换 `graphics` / `audio` / `codec` / `camera` 开关，并打开全屏虚拟显示器。

*可选*：如需在 macOS、Linux 或 Windows 上用标准 `docker` 与 `docker compose` 远程操控手机，启动 `devtools docker` 隧道即可——支持直接从已安装的 APK 中免编译提取单一跨平台 **Cosmopolitan Fat APE** 可执行文件：

```sh
# 免编译直接从手机提取跨平台 x86_64 + aarch64 单一 Fat APE 可执行文件
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/host/devtools > devtools
chmod +x devtools && ./devtools --device "$DEVICE_SERIAL" docker
```

另开一个终端，即可通过 `asl` context 直接使用原版 Docker CLI：

```sh
# 运行原生 ARM64 与转译的 x86_64 容器
docker --context asl run --rm alpine uname -m
docker --context asl run --rm --platform linux/amd64 alpine uname -m

# 构建并在手机屏幕拉起未修改的 Phosh（或 tests/desktop/plasma-mobile）Wayland 桌面
docker --context asl build -t rosetta-phosh:trixie tests/desktop/phosh
docker --context asl run -d --name rosetta-desktop rosetta-phosh:trixie
./devtools --device "$DEVICE_SERIAL" display open rosetta-desktop

# 在容器内用原版 NVIDIA Triton 客户端调用宿主 NPU / ONNX Runtime 加速推理
docker --context asl run --rm --label dev.asl.inference=true python:3.12-slim sh -c '
  pip install -q "tritonclient[grpc]" && python3 -c "
import tritonclient.grpc as g
c = g.InferenceServerClient(url=\"unix:///mnt/asl/run/inference/grpc.sock\")
print(c.is_server_live(), c.get_server_metadata(as_json=True))
"'
```

Split APK 按需安装、dexopt 预编译与底层 `devtools runsc` 用法见[运行指南](docs/guide/running.md)与[常见问题](docs/guide/troubleshooting.md)。

## 与其他 Android Linux 方案对比

| 维度 | **Rosetta（ASL）** | **[Oronix](https://github.com/qrzbing/oronix)** | **[Droidspaces](https://github.com/ravindu644/Droidspaces-OSS)** | **[Termux](https://github.com/termux/termux-app) / [`proot`](https://github.com/proot-me/proot) / [Winlator](https://github.com/brunodev85/winlator) / [DroidDesk](https://github.com/orailnoor/DroidDesk)** | **[Android Linux Terminal (AVF)](https://source.android.com/docs/core/virtualization)** |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **前置要求与 SDK** | **零 Root、零 KVM、手机端免 ADB/开发者选项**；现代 `minSdk 29` · `targetSdk 37`（支持 4 KiB 与 16 KiB 宿主页内核） | 免 Root、免 VM（Android 10+，`arm64-v8a`）；Android 12+ 建议经 ADB/设置解除幻影进程限制 | **必须 Root**（KernelSU / Magisk / APatch）+ **开启命名空间/cgroup 的定制内核** | 免 Root；Android 12+ 需开发者选项/ADB 解除 32 进程限制；为绕过 Android 10+ W^X（`execve` 禁令）通常将 `targetSdk` 锁死在 `≤ 28` | 免 Root；仅限支持 **pKVM** 的设备（Pixel 及部分 Android 15+ 机型） |
| **执行引擎与进程模型** | 用户态 Linux 内核（gVisor `Sentry`）+ 内存内单层 Rust DBT（`shim`），运行于 AMS 托管 `Service` 进程池（`:employee0..511`，零宿主 `execve`，**天生免疫幻影进程杀手**） | 进程内 `janux`（`seccomp-bpf` + `SIGSYS` + 用户态 `exec`）；热路径 syscall 直通宿主内核（较 `proot` 快 6–30×） | 原生宿主内核容器（PID/Mount/Net/IPC/UTS/User 命名空间 + cgroup v1/v2）；独立于 App 生命周期运行 | 原生 Bionic（`Termux`）或基于 `ptrace` 的 `proot` 拦截；直接 `fork()`/`execve()` 无托管子进程 | 硬件级 **pKVM** 虚拟机内运行完整独立 Linux 客体内核 |
| **容器引擎、Init 与生态** | 内嵌 **`dockerd` + `containerd` + BuildKit** + `runsc` OCI、命名空间、cgroup、`/dev/ntsync`、热快照与宿主原生 WebUI | 共享 `/nix` 多实例生态 + Nix Store 与预设；无内核容器、不支持 `systemd`、Docker 或 `/dev/fuse` | 完整发行版（Ubuntu/Debian/Arch/Alpine/NixOS/OpenWrt），原生 **`systemd`/OpenRC（PID 1）** 与嵌套 Docker/Podman | `pkg`/`apt`、`proot` 发行版 rootfs 或 Wine 容器；无法运行真实 Docker Engine 与内核命名空间 | 完整 Debian 虚拟机，原生支持真内核、`systemd`、Docker 与 FUSE |
| **跨架构与 Windows 兼容** | 内置**单层 `shim`（A64/x86/x64）** 经 `/dev/xta64` 统一驱动 Linux Box64/Box32 与原生 ARM64 Wine 10/11（ARM64EC/WoW64）；`containerd` 原生多架构 | ARM64 原生；通过 Nix 预设可选叠加 Box64 + Wine + DXVK | 同二进制编译适配宿主架构（无内置 ISA 翻译）；ARM 跑 x86 需容器内自装 Box64/QEMU | ARM64 原生；Winlator 集成 Box64/FEX + Wine 运行 Windows 应用与游戏 | ARM64 客体内核；x86 需在客体内借助 `binfmt`/Box64/QEMU |
| **图形显示与 GPU 加速** | **独占虚拟 DRM/KMS（`/dev/dri/card0`）** + Tier 1 HWC 直扫运行未修改 Phosh/Plasma/GNOME；原厂 GLES 3.2 & Vulkan 1.1–1.4 + MobileGlues GL 4.0 / Zink GL 4.6 + 内置 Turnip/PanVK/RADV | **宿主内置 Wayland 与 Rootless X11**（单应用原生安卓窗口、分屏、拖放、压感笔、外接 4K、VR 串流）；Turnip（Adreno）与实验性 Mali PanVK + Zink（其余回退 CPU） | 核心无头；桌面依赖外部 [Zygone](https://github.com/ravindu644/zygone)（Root 模块）、Anland 或 `Termux:X11`，配合原生 `/dev` GPU / VirGL / Turnip | 外接 [`Termux:X11`](https://github.com/termux/termux-x11) / VNC / 内置 X11 服务；依工具使用 VirGL / Turnip / Vortek | 早期图形显示 / `virgl` 虚拟化 |
| **网络与外设虚拟化** | 扁平 L2 网桥、NAT、端口发布、多网络路由绑定 + **全公开 SDK** 的 USB（`usbdevfs`）、蓝牙（BlueZ）、vTPM 2.0、V4L2/VA-API 硬编解码、CameraX、Oboe 音频与 KServe v2 NPU | 共享宿主网络；PulseAudio↔AAudio（含麦）、震动手柄、数位笔压感、KeyBridge 与原生文件选择器 | 真内核网络命名空间（NAT / OpenWrt 网关 / Macvlan）+ 一键直通宿主真实 `/dev`（USB、块设备、GPU） | 共享宿主网络；经 `Termux:API` / PulseAudio / 配套工具接入，缺乏内核级外设虚拟化 | 虚拟机虚拟化网络与存储；宿主外设直通能力有限 |
| **性能特征与取舍** | **99.3% 原生 GPU**、**96.2% 原生 SciMark2**、**1.34× 原版 Box64 CoreMark**；syscall/`fork` 开销高于原生（Sentry IPC 与 AMS 进程池） | **~1.4 MB APK** 带来近原生 CPU/I/O 热路径；因共享 `seccomp` 过滤器，浏览器/Electron 默认 `--no-sandbox`，GPU 加速依赖 Turnip/PanVK | **100% 原生速度**（~450 KB 静态二进制，150–750 ms 启动，杀 App 不掉线）；默认特权容器（可选 `userns`），Root + 刷内核门槛高 | 原生 Bionic 零开销（`Termux`），`proot` 下 `ptrace` I/O 开销大；CLI 与 Windows 游戏生态成熟 | 最强硬件级 VM 隔离与真内核；存在 VM 内存/启动开销且支持机型较窄 |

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
自研 Rust JIT（<code>shim</code>）将 <code>arm64</code> ELF、Linux <code>x86</code>/<code>x86_64</code>（Box64/Box32）与原生 ARM64 Wine 10/11（ARM64EC / WoW64）单层直译为 A64，零双重翻译并配备 L2 持久代码缓存。
<p><a href="docs/subsystems/execution/overview.md">shim 执行端</a> · <a href="docs/subsystems/execution/x64-compat.md">x86 / x64 兼容层</a> · <a href="docs/subsystems/execution/wine-compat.md">Wine 仿真器</a></p>
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/assets/showcase/desktop-gpu.webp"><img src="docs/assets/showcase/desktop-gpu.webp" alt="独占虚拟 DRM/KMS 与 Tier 1 HWC 直扫运行三大原生桌面及 99% 原生 GPU 基准"></a>
<h3>原生 Linux 桌面与 99% 原生 GPU</h3>
独占虚拟 DRM/KMS（<code>/dev/dri/card0</code>）、<code>evdev</code> 与 Tier 1 HWC 直扫运行未修改 Phosh、Plasma Mobile 与 GNOME 48.7；提供 Vulkan 1.1–1.4、GLES 3.2、MobileGlues GL 4.0、Mesa Zink GL 4.6 及内置/自定义 Vulkan 驱动注入（Turnip / PanVK / RADV）。
<p><a href="docs/subsystems/graphics/architecture.md">图形架构</a> · <a href="docs/subsystems/graphics/desktop.md">原生桌面</a> · <a href="docs/subsystems/graphics/rendering.md">渲染栈</a></p>
</td>
<td valign="top">
<a href="docs/assets/showcase/hardware-io.webp"><img src="docs/assets/showcase/hardware-io.webp" alt="基于公开 Android SDK 实现的零 Root USB、蓝牙、vTPM 2.0、硬编解码、摄像头与音频虚拟化"></a>
<h3>零 Root 全栈硬件虚拟化</h3>
全部外设严格基于公开 Android API 实现 —— 零 Root、零 Shizuku、零 <code>@hide</code>。提供零中转 <code>usbdevfs</code> USB 直通、BlueZ 5.88 <code>AF_BLUETOOTH</code>、TEE 加密 vTPM 2.0、171 FPS V4L2/VA-API 硬解、CameraX <code>/dev/video*</code> 与 AAudio MMAP 音频。
<p><a href="docs/subsystems/devices/usb.md">USB</a> · <a href="docs/subsystems/devices/bluetooth.md">蓝牙</a> · <a href="docs/subsystems/devices/tpm.md">vTPM 2.0</a> · <a href="docs/subsystems/media/codec.md">编解码</a> · <a href="docs/subsystems/media/camera.md">摄像头</a> · <a href="docs/subsystems/media/audio.md">音频</a></p>
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/assets/showcase/npu-inference.webp"><img src="docs/assets/showcase/npu-inference.webp" alt="KServe v2 与 NVIDIA Triton gRPC 宿主 NPU 加速推理，支持 ONNX Runtime、高通 QNN、联发科 NeuroPilot 与 /dev/shm 零拷贝"></a>
<h3>宿主 NPU 与 KServe v2 加速推理</h3>
容器内直接用原版 Triton 客户端连接 <code>/mnt/asl/run/inference/grpc.sock</code>，直调宿主 ONNX Runtime 1.32、NNAPI、高通 QNN（Hexagon HTP）与联发科 NeuroPilot，并经 <code>/dev/shm</code> 实现防 <code>SIGBUS</code> 零拷贝张量传输。
<p><a href="docs/subsystems/inference/overview.md">宿主加速推理</a> · <a href="LICENSE-EXCEPTION">AGPL §7 厂商库例外</a></p>
</td>
<td valign="top">
<a href="docs/assets/showcase/conformance-net.webp"><img src="docs/assets/showcase/conformance-net.webp" alt="255/259 gVisor ARM64 系统调用、34/34 Box64 官方套件、13.59 Gbps 宿主网络与 581 ns decorfs v2 stat"></a>
<h3>Linux ABI 验收、高速网络与 <code>decorfs</code> v2</h3>
通过 255/259 项 gVisor 上游 ARM64 系统调用目标（14,231 测试体）与 34/34 项 Box64 官方套件。实测 13.59 Gbps 宿主 TCP、7.12 Gbps NAT、3.95 Gbps 零重传 L2 网桥，以及 581 ns 缓存 POSIX <code>stat</code>。
<p><a href="docs/results/acceptance.md">验收结果</a> · <a href="docs/subsystems/kernel/network.md">容器网络</a> · <a href="docs/subsystems/decorfs/overview.md">decorfs v2</a></p>
</td>
</tr>
</table>

### 更多工作流

- **原生 ARM64 Wine 10/11** — 在 `/mnt/asl/opt/xta64/wine/` 内置无 CRT 薄 PE 仿真 DLL（`asl.xtajit64.dll` ARM64EC 与 `asl.xtajit.dll` WoW64）并配合 Linux `/dev/ntsync`，在单一 `shim` 上直接运行 Windows x86/x64 载荷，见[Wine 仿真器](docs/subsystems/execution/wine-compat.md)。
- **热 Checkpoint 与 Restore** — 支持保存运行中容器（含 `--leave-running` 与 AndroidKeyStore TEE 加密的 vTPM 2.0 状态）并在新 Sentry 中无缝恢复，见[Checkpoint 与 Restore](docs/subsystems/kernel/checkpoint.md)。
- **脱离 Docker 直接运行 OCI Bundle（`devtools runsc`）** — 支持 `run`、`exec`、`ps`、`pause`、`resume`、`checkpoint` 与 `restore` 直接启动自备 rootfs，见[`devtools runsc`](docs/guide/running.md#3-进阶直接使用-devtools-runsc)。
- **宿主生态无缝投影** — 按标签指定容器出口网络（`dev.asl.network.bind` 绑定 Wi-Fi / 蜂窝 / VPN / 以太网）、只读共享系统字体（`dev.asl.fonts`）与原子热更新 Android 系统/用户 CA 根证书（`dev.asl.ca-certs`）。

## 真机基准

### 计算与多架构二进制翻译（`shim`）

| 基准项目 | A64 原生 | `shim` A64 | 原版 Box64 | `shim` x64 | `shim` A64 / 原生 | `shim` x64 / Box64 |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **CoreMark**（iterations/s ↑） | 17,677 | **16,296** | 9,056 | **12,164** | **92.2%** | **1.34×** |
| **SciMark2**（MFlops ↑） | 1,765 | **1,698** | 1,075 | **1,092** | **96.2%** | **1.02×** |
| **7-Zip `b`**（MIPS ↑） | 3,003 | **2,610** | 2,263 | **2,214** | **86.9%** | **0.98×** |
| **SQLite `speedtest1`**（秒 ↓） | 5.28 s | **8.38 s** | 10.86 s | **11.12 s** | **63.0%** | **0.98×** |

### GPU、桌面、网络、媒体与存储

| 负载场景 | 原生 / 基线 | Rosetta 实测 | 相对原生 / 收益 |
| :--- | ---: | ---: | ---: |
| **GFXBench 5.0 Aztec Ruins**（ES 3.2 & Vulkan，1080p/1440p） | 18.49 / 6.81 / 19.56 / 7.11 FPS | **18.49 / 6.77 / 19.32 / 7.04 FPS** | **99.3% 几何均值**（98.8%–100.0%） |
| **`vkmark` 800×600 / 1080×1920**（Vulkan，全 13 场景） | 4,776 / 1,587 | **4,729 / 1,491** | **99.0% / 94.0%** |
| **Phosh / Plasma Mobile / GNOME 48.7**（120 Hz 真机实屏） | Tier 1 HWC `DEVICE` | **106.2 FPS** 拖拽 · **0 ms** 静置 | 8× 压测 EGL 泄漏 **+0 KiB** |
| **TCP 网络吞吐**（`host` / NAT / L2 网桥 4 流） | 23.84 Gbps `native_lo` | **13.59 / 7.12 / 3.95 Gbps** | 网桥 **0 重传** |
| **文件系统（`decorfs` v2）**（`CreateUnlink` / 3 级 `StatAt`） | 4,901 µs（v1）/ 6,634 ns（`Shared`） | **39.1 µs / 581 ns** | **125× / 11.4× 提速** |
| **硬件视频解码与音频**（1080p60 V4L2/VA-API · AAudio MMAP） | FFmpeg 软解 / 纯 socket | **171 FPS（`PSNR=inf`）· 25.9 ms** | 总 CPU 降 **1.7–2.5× / 2.23×** |

<details>
<summary>测试硬件、产物模式与完整报告链接</summary>

- **计算（`shim`）**：Redmi 22101317C（Snapdragon 4 Gen 1 / SM4375，Android 14，双核 Cortex-A78 @ 2.02 GHz），`release` 独立 Hosted 路径对照同机原生 A64 与原版 Box64（三轮中位数，自检哈希一致）。单线程 `getpid` **0.75 µs**（A64）/ **0.74 µs**（x64）；x64→A64 `sin` **28.3 ns**（快于原版 Box64 的 30.6 ns）。详报：[shim.md](docs/results/shim.md)。
- **GPU 与桌面**：Redmi 22101317C（Adreno 619，1080×2400 @ 120 Hz），`rosetta-release.apk`（8 核）。GFXBench 4.0 1080p 离屏 5 场景几何均值 **85.5%**（4 项 GPU 受限场景 **97.7%–100.6%**，CPU draw-call 压测 `gl_driver2_off` **47.1%**）。视频硬解采自 Qualcomm Venus（`rosetta-debug.apk`）。详报：[graphics-and-desktop.md](docs/results/graphics-and-desktop.md)。
- **网络、存储、音频与验收**：网络采自 `rosetta-release.apk`（[network.md](docs/results/network.md)）；`decorfs` v2 release 微基准（[filesystem.md](docs/results/filesystem.md)）；AAudio MMAP Exclusive 采自 Honor YAL-AL10 `rosetta-release.apk`、多流 A/B 采自 Redmi `rosetta-debug.apk`（[audio.md](docs/results/audio.md)）；gVisor ARM64 基线（255/259 目标、461/465 分片、14,231 测试体）与 Box64 v0.4.4（34/34）采自 API 36 模拟器，Linux `ntsync`（12/12 可跑 + 5/5 契约）采自 Redmi 真机（[acceptance.md](docs/results/acceptance.md)）。

</details>

## 工作原理

- **为什么采用 DBT + AMS Service 进程池（免幻影进程查杀、`minSdk 29` / `targetSdk 37`）** — Android 10+ 禁止从应用可写数据目录执行宿主 `execve()`（SELinux W^X），Android 12+ 又通过幻影进程杀手（Phantom Process Killer）强制查杀超过 32 个的无托管 `fork()` 子进程。Rosetta 从架构底层根除这两道限制：全部工作端均运行于 512 槽位 AMS 托管 `Service` 进程池（`:employee0..511`），由 Rust 动态翻译引擎 `shim` 经 `platform/asl` 共享内存门铃在内存内直译执行 `arm64`、Linux `x86`/`x86_64`（Box64/Box32）与 Wine ARM64EC/WoW64——零宿主 `execve()`、零开发者选项、免 ADB 即可稳定运行。
- **用户态 Linux 内核（`Sentry`）** — 每个容器运行独立的 gVisor `Sentry` 进程，同进程承载 `decorfs` v2 POSIX 存储、进程内零中转 `usbdevfs` 直通，并将无压缩 16 KiB EROFS 客体载荷只读懒挂至 `/mnt/asl/`。
- **模块化进程树与动态分包** — 单一 `:supervisor` 监管进程（`SupervisorService`）在 **11 个 App Bundle 模块**（`base` + 10 个可选分包）上调度 **10 类 SPI 角色**，具备父死子停级联回收、动态 FGS 租约与无 Broker 的 P2P D-Bus（`zbus` ↔ `godbus`，支持 `SCM_RIGHTS` FD 传递）。

[![Rosetta 系统架构：SupervisorService 编排核心执行进程树（engine、sentry、executor）经 platform/asl 共享内存协作，并按需拉起硬件虚拟化动态分包](docs/assets/architecture-zh.svg)](docs/assets/architecture-zh.svg)

<details>
<summary>10 类 SPI 角色、11 模块动态分包与跨语言 IPC 边界</summary>

| 角色 | 分包归属 | 生命周期 | 核心职责 |
| :--- | :--- | :--- | :--- |
| `engine` | `base` | `Persistent` | `dockerd` + embedded `containerd` + BuildKit + 扁平 L2 虚拟网桥 |
| `sentry` | `base` | `OnDemand` | 每容器 gVisor 内核、`decorfs` v2、进程内 `usbdevfs` 直通与 EROFS 资产 |
| `executor` | `base` | `OnDemand`（池化） | 单地址空间 Rust `shim` DBT（`platform/asl`），自适应空闲复用池 |
| `graphics` | `split_graphics` | `OnDemand`（子进程） | 虚拟 DRM/KMS、`evdev`、多线程 Kumquat GPU、Tier 1/2 呈现与显示客户端 |
| `audio` | `split_audio` | `SharedSingleton` | 嵌入式 PulseAudio 17.0 + Oboe/AAudio 输出（`asl_output`）与麦克风（`asl_input`） |
| `codec` | `split_codec` | `SharedSingleton` | 硬件视频解码（`/dev/video32`，`MediaCodec`）与编码（`/dev/video33`，`AMediaCodec`） |
| `camera` | `split_camera` | `SharedSingleton` | CameraX 1.7.0 虚拟 `/dev/video0..N`，支持 CPU `memfd` 与 AHB 零拷贝扇出 |
| `bluetooth` | `split_bluetooth` | `SharedSingleton` | 公开 Android SDK + BlueZ 5.88 LGPL（`/sys/class/bluetooth/hci0`、`AF_BLUETOOTH`） |
| `tpm` | `split_tpm` | `OnDemand`（子进程） | 每容器 `libtpms` TPM 2.0（`/dev/tpm0`、`/dev/tpmrm0`）+ AndroidKeyStore TEE |
| `inference` | `split_inference` + 厂商分包 | `SharedSingleton` | KServe v2 gRPC（ONNX Runtime 1.32 + NNAPI + `split_inference_{qnn,neuropilot}` + `/dev/shm`） |

加上 `split_devtools`（`DevToolsProvider` + Fat APE 宿主工具）共 **11 个分发模块**。全仓跨语言契约单源定义于 `contracts/`（Protobuf、AIDL、Parcel、P2P D-Bus、二进制 ABI）：Kotlin ↔ Go 经 `gobind` + JNA，Kotlin ↔ Rust 经 `UniFFI 0.33` 覆盖全部 10 个宿主 Rust 库（零手写 JNI），Kotlin ↔ Kotlin 经 `@BinderService` KSP2，Sentry ↔ Executor 经 `IExecutor` NDK Binder。详见[总体架构](docs/architecture/overview.md)与[模块职责](docs/architecture/modules.md)。

</details>

## 能力标签

所有宿主硬件扩展默认关闭且零暴露，通过标准 OCI 容器标签（`docker run --label ...` 或 Compose `labels:`）按需声明式开启：

| 标签（`dev.asl.*`） | 允许值 | 容器内暴露能力 |
| :--- | :--- | :--- |
| `dev.asl.graphics` | `true` / `false` | 虚拟 DRM/KMS（`/dev/dri/card0`）、`/dev/input/event0..3`、Vulkan 1.1–1.4、GLES 3.2、GL 4.0/4.6 与全屏 HWC 显示（默认联动 `codec` 与 `fonts`） |
| `dev.asl.graphics.vulkan-driver` | `system` \| `builtin:<id>` \| `custom:<hex16>` \| 宿主 `.so` 绝对路径 | 配合 `dev.asl.graphics=true` 选择内置 MIT Vulkan 驱动（`turnip` / `radv-xclipse` 需 API 30+、`panvk` / `panvk-bifrost` 需 API 29+）、已导入驱动或宿主 `.so` |
| `dev.asl.audio` | `true` / `false` | PulseAudio `/mnt/asl/run/pulse/native`（`PULSE_SERVER`）、`asl_output` 与 `asl_input` 麦克风 |
| `dev.asl.codec` | `true` / `false` | 硬件 V4L2 M2M / VA-API 解码（`/dev/video32`）与编码（`/dev/video33`），支持无头单独开启 |
| `dev.asl.camera` | `true` / `false` | V4L2 Capture `/dev/video0..N`（CameraX 1.7.0，零开镜列举，CPU/AHB 零拷贝） |
| `dev.asl.bluetooth` | `true` / `false` | `/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH`（MGMT 1.19、BLE GATT、RFCOMM、L2CAP CoC、BLE 外设） |
| `dev.asl.usb` | `true` / `false` | 动态 `/dev/bus/usb/*`、sysfs、`/run/udev` 与热插拔 uevent；零中转内核 `usbdevfs` FD |
| `dev.asl.tpm` / `dev.asl.tpm.name` | `true` / `1–64` 字符名 | 软件 TPM 2.0（`/dev/tpm0`、`/dev/tpmrm0`），TEE AES-256-GCM 静态加密及可选持久化槽位 |
| `dev.asl.inference` | `true` / `false` | KServe v2 gRPC `/mnt/asl/run/inference/grpc.sock`、`/mnt/inference/models`、ORT + NPU SPI + `/dev/shm` |
| `dev.asl.fonts` / `dev.asl.ca-certs` | `true` / `false` | 只读系统/宿主字体（`/mnt/asl/opt/fonts/`）与原子热更新 Android CA 根证书（`SSL_CERT_FILE`） |
| `dev.asl.network.bind` | `wifi` \| `cellular` \| `ethernet` \| `vpn` \| `bluetooth` \| `usb` \| `iface:<名>` | 将容器出站流量与 DNS 绑定至指定 Android 网络（离线时 fail-closed） |
| `dev.asl.allow-suid` | `true` / `false` | 允许非 root 会话使用 setuid/setgid 位（如桌面容器内免密 `sudo`） |

## 已知边界

- **宿主机页大小** — 支持 **4 KiB** 与 **16 KiB** 宿主页内核（16 KiB 宿主经混合子页 4 KiB 虚拟化透明运行 4 KiB 客体页，已在 API 36 16 KiB 模拟器完成验收）；暂不支持 64 KiB 等其他宿主页内核。
- **同 UID 安全模型** — Rosetta 以非 Root 设备上的极致性能为先。所有 Employee 进程共用同一应用 UID；仅 `a64-exec-*` 线程安装轻量 seccomp 拒绝表。请仅运行可信镜像，并将容器代码与应用数据视为同一信任边界，见[安全模型](docs/architecture/security.md)。
- **内核与地址窗口** — 客体虚拟地址窗口上限为 **312 GiB**（不支持 48 TiB 处的 `MAP_FIXED`）；`io_uring` 与 `nftables` 保持关闭；宿主拒绝的终端 ioctl 原样返回错误。
- **Checkpoint 范围** — 开启 `graphics`、`codec`、`camera`、`bluetooth`、`usb`、`inference`、`fonts`、`--network host` 或多容器沙箱时不支持 checkpoint（`tpm` 支持热快照且绑定本机 KeyStore）。
- **x86 / x86\_64 与 Wine** — 兼容范围取决于 Box64/Box32 库包装、Wine ARM64EC/WoW64 接口与 `shim` 前端能力。

## 从源码构建

全仓采用单一 **Bazel 9（Bzlmod + BuildBuddy RBE）** 构建，统一编译全部 6 种语言（Rust Edition 2024、Go、Kotlin 2.5、C/C++、Python、TypeScript）、客体 EROFS 镜像与 APK/AAB。直接用 **Android Studio** 打开仓库根目录即可通过极薄 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`）同步全部模块，编译 100% 委托 Bazel 完成。

```sh
# 构建单体 APK、模块化 Split APK 与 11 模块 Android App Bundle (.aab)
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_release_splits //app:rosetta_release_aab

# 运行全仓库唯一质量门（全语言单测、Lint、Qodana K2、ELF/APK 审计与目录 DAG 门禁）
bazel test --build_tests_only //...

# 一键格式化全仓源码
bazel run --config=local //bazel/lint:format
```

详见[构建指南](docs/development/building.md)、[质量门禁](docs/development/quality.md)、[AGENTS.md](AGENTS.md) 以及位于 [docs/README.md](docs/README.md) 的 **59 篇六层工程文档**。

## 许可证

本仓库以 **[GNU Affero General Public License v3.0（AGPL-3.0）](LICENSE)** 发布，并附带面向未修改专有厂商硬件加速运行库的 **[AGPL-3.0 §7 链接例外](LICENSE-EXCEPTION)**（涵盖高通 QNN / Hexagon HTP、联发科 NeuroPilot 与厂商 GPU/Vulkan/NPU 用户态驱动）。第三方组件保留各自许可证。

致谢所有杰出的上游开源项目：[gVisor](https://gvisor.dev/)、[Moby / Docker](https://github.com/moby/moby)、[containerd](https://containerd.io/)、[BuildKit](https://github.com/moby/buildkit)、[Arcane](https://github.com/getarcaneapp/arcane)（`app/webui` 上游 BSD-3-Clause）、[Box64](https://github.com/ptitSeb/box64)、[gfxstream](https://android.googlesource.com/platform/hardware/google/gfxstream)、[MobileGlues](https://github.com/MobileGL-Dev/MobileGlues)、[Mesa](https://www.mesa3d.org/)、[PulseAudio](https://www.freedesktop.org/wiki/Software/PulseAudio/)、[Oboe](https://github.com/google/oboe)、[BlueZ](https://www.bluez.org/)、[libtpms](https://github.com/stefanberger/libtpms)、[ONNX Runtime](https://onnxruntime.ai/) 与 [Cosmopolitan](https://github.com/jart/cosmopolitan)。
