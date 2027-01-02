# Rosetta 文档中心

**Rosetta（Android Subsystem for Linux，ASL）在普通现代 Android 应用里运行未修改的 `arm64`、`x86`、`x86_64` Linux 容器、硬件加速桌面和原生 ARM64 Wine 程序，无需 Root、KVM 或 ADB。** 全仓共 **63 篇**六层工程文档（外加看板娘视觉规范附录和 `docs/todo/` 两份待办上下文），遵循“同一事实只在最权威的一处维护，其余页面链接引用”的原则；遇到陌生缩写可随时查阅[术语表](guide/glossary.md)。

```mermaid
flowchart LR
    L1["1. 上手运行 · guide/"] --> L2["2. 全局心智 · architecture/"]
    L2 --> L3["3. 子系统专题 · subsystems/"]
    L2 --> L4["4. 开发构建 · development/"]
    L4 --> L5["5. 测试验收 · testing/"]
    L5 --> L6["6. 真机实测 · results/"]
```

---

## 一、必读核心路径（核心心智 ~10 篇）

首次接触仓库建议按目标只读对应核心路径，再按需查阅下方专题参考目录：

| 你的目标 | 核心必读顺序 |
|---|---|
| **上手跑容器、桌面与硬件扩展** | [快速上手](guide/running.md) → [能力标签字典](guide/labels.md) → [排查问题](guide/troubleshooting.md) |
| **建立全局架构心智（核心 5 篇）** | [总体架构](architecture/overview.md) → [模块职责](architecture/modules.md) → [存储布局](architecture/storage-layout.md) → [安全模型](architecture/security.md) → [子页虚拟化](subsystems/execution/subpage-virtualization.md) |
| **拉源码、构建、提 PR 与排错** | [构建指南](development/building.md) → [质量检查](development/quality.md) → [测试索引](testing/overview.md) → [验收契约](testing/validation.md) |
| **评估选型与真机性能** | [方案对比](../README.zh-CN.md#与其他-android-linux-方案对比) → [验收结果](results/acceptance.md) → [执行](results/shim.md) · [GPU](results/gpu.md) · [桌面](results/desktop.md) · [Wine](results/wine.md) · [编解码](results/codec.md) |

---

## 二、专题参考目录

### 1. 快速上手与参考（`guide/`）

| 文档 | 一句话职责 |
|---|---|
| [快速上手与日常运行](guide/running.md) | 设备要求、安装、手机 App / `:webui` 与宿主机 `docker --context asl` 三步体验 |
| [容器能力开关（`dev.asl.*` 标签字典）](guide/labels.md) | **权威 `dev.asl.*` 标签表**、允许值、前置分包与共享网络子容器边界 |
| [进阶 CLI 与 OCI](guide/cli-and-oci.md) | 脱离 Docker 使用 `devtools runsc`、OCI `bundle/config.json`、x86/x64 与 Wine |
| [排查问题](guide/troubleshooting.md) | 按连接、引擎、图形/媒体、外设/推理与程序文件分域的故障现象速查 |
| [术语表](guide/glossary.md) | 运行、进程、通信、图形、存储与二进制翻译高频词速查 |

### 2. 全局架构（`architecture/`）

| 文档 | 一句话职责 |
|---|---|
| [总体架构](architecture/overview.md) | **权威 10 类 EmployeeType 与 14 模块（`base` + 13 Split）**、指令执行链路、跨语言边界、ASL/Rosetta 命名边界与已知限制 |
| [模块职责](architecture/modules.md) | **权威 12 顶层目录与依赖 DAG**、语言目录规范、单目录单模块 AST 门禁与 512 槽清单 |
| [应用界面与启动](architecture/app-ui.md) | `SplitComponentFactory`、三层视图栈、`:webui`、外接屏 OLED 伴侣界面与并发冷启动 DAG |
| [存储布局](architecture/storage-layout.md) | **权威 `<dataDir>` 唯一所有权**、`run/` 端点、`supervisor.db` 事务与崩溃清理行为 |
| [安全模型](architecture/security.md) | 同 UID 信任边界、执行线程轻量 seccomp、`PR_SET_DUMPABLE` 与 `:webui` Gate Cookie 隔离 |

### 3. 核心子系统（`subsystems/`）

每篇顶部均声明经 CI 校验的 `对应代码：` 范围。

#### A. 进程与跨语言通信底座（`process/` · `ipc/`）

| 文档 | 一句话职责 |
|---|---|
| [服务、进程树与管理链](subsystems/process/architecture.md) | `EmployeeService`/`EmployeeFactory` SPI、启动策略、槽位交接、Hilt 注入与动态 FGS 租约 |
| [生命周期、级联停止与复用池](subsystems/process/lifecycle.md) | 启动、`retainSelf`、Supervisor 重启认养、父死子停级联回收与自适应空闲 executor 池 |
| [Binder RPC 与共享字节通道](subsystems/ipc/binder.md) | `@BinderService` 协程 RPC、`BinderDiscovery` 无 Broker 发现与共享内存字节通道 |
| [跨语言原生绑定与契约](subsystems/ipc/native-bindings.md) | **权威 FFI 与 `contracts/` 契约索引**：`gobind`、UniFFI、NDK Binder 与 P2P D-Bus |
| [Executor 通道与映射文件](subsystems/ipc/executor-channel.md) | `IExecutor` NDK Binder 控制面、信号 pipe、映射 FD 交付与自适应闲置缓存 |

#### B. 内核、引擎、存储与指令翻译（`kernel/` · `engine/` · `decorfs/` · `execution/`）

| 文档 | 一句话职责 |
|---|---|
| [内核能力与虚拟设备](subsystems/kernel/capabilities.md) | 根挂载、宿主 UDS、虚拟 cgroup、PTY、全量扩展设备节点（含 `/dev/ntsync`）与 `memfd` 内存 |
| [asl 执行平台](subsystems/kernel/asl-platform.md) | 原生 `platform/asl`、`ProtocolBytes = 0x814000` 共享协议区、亲和门铃与优先级降权 |
| [运行时资产与 rootfs](subsystems/kernel/assets-and-rootfs.md) | 16 KiB 无压缩 EROFS、`/mnt/asl/` 懒挂载、系统字体（`hostfonts`）与 CA 根证书热同步 |
| [容器网络](subsystems/kernel/network.md) | `hostinet`、`netring` 共享内存网卡、NAT 网关、多网络路由绑定、端口发布与原生 DNS |
| [Checkpoint 与 Restore](subsystems/kernel/checkpoint.md) | 容器状态保存、vTPM 热快照集成、新 Sentry 恢复链路与支持边界 |
| [Android 宿主兼容层](subsystems/kernel/hostcompat.md) | `pkg/hostcompat` 对 Android/Bionic 内核差异（`statx`/`membarrier`/定位 I/O 等）的封装 |
| [容器引擎](subsystems/engine/overview.md) | 常驻 `dockerd` + embedded `containerd` + BuildKit、`dev.asl.*` 内部装配与扁平 L2 网桥 |
| [decorfs 概览与语义](subsystems/decorfs/overview.md) | 宿主 VFS 虚拟所有权、DAC 临时权限适配、硬链接模拟（l2s）与使用限制 |
| [decorfs 内部实现](subsystems/decorfs/internals.md) | `AFS2`/`AFM2` v3（32-bit CRC32C）256 桶、`l2s.intent` 崩溃恢复、Scrub 与 `Exclusive` 缓存 |
| [shim 执行端概览](subsystems/execution/overview.md) | 用 Rust 编写的动态二进制翻译器（DBT）总体结构：A64 / x86 / x64 三前端、共享 IR、用 Rust 实现的辅助例程（Helper）与能力边界 |
| [4 KiB / 16 KiB 双宿主页与子页虚拟化](subsystems/execution/subpage-virtualization.md) | **权威三层双页设计**：gVisor 相位对齐、Executor 624 MiB PTE/`AliasPool` 与 DBT Soft-MMU |
| [代码生成](subsystems/execution/codegen.md) | 寄存器契约、基址影子、直接模式访存、系统指令、控制流区域与目标 CPU 特性 |
| [故障与中断恢复](subsystems/execution/recovery.md) | 精确架构状态恢复、Helper 跳板、x86/x64 延迟标志、部分进度指令与信号处理 |
| [Hosted 执行](subsystems/execution/hosted.md) | 线程生命周期、`RunControl` 无锁许可、映射编辑暂停与关闭回收 |
| [缓存与代码一致性](subsystems/execution/cache-and-coherence.md) | 源码取码、64 MiB L1 Arena、`SHC3` L2 持久缓存、两级跳转表与自修改代码一致性 |
| [x86 / x86_64 兼容层](subsystems/execution/x64-compat.md) | `/dev/xta64` 平台中立接口、汇编互调桥（`interwork`）、Box64/Box32 ELF 装载与库包装 |
| [原生 ARM64 Wine 仿真器](subsystems/execution/wine-compat.md) | 不依赖 CRT 的轻量 PE DLL（`asl.xtajit{64,}.dll`）、ARM64EC/WoW64 热路径与 `pe_audit` |
| [x86 / x64 前端指令语义](subsystems/execution/x64-frontend.md) | 控制流与标志融合、32/64 位整数与串指令、内存序与原子访存、SSE/x87 与 SIMD 降级 |

#### C. 图形显示、媒体、外设与加速推理（`graphics/` · `media/` · `devices/` · `inference/`）

| 文档 | 一句话职责 |
|---|---|
| [图形与显示架构](subsystems/graphics/architecture.md) | `GraphicsService`、虚拟 DRM/KMS、Kumquat GPU、Tier 1/2 呈现与前台显示客户端层 |
| [输入设备、外接屏投屏与全面屏适配](subsystems/graphics/input-and-external.md) | 7 节点 `evdev`、单输出 `Presentation`、OLED 触控板/手写笔、Pointer Capture 与全面屏防误触 |
| [原生桌面集成、KMS 热插拔与 `asl-guest-agent`](subsystems/graphics/desktop-integration.md) | KMS 热插拔、软键盘避让、`asl-guest-agent` 4 模式、128 KiB 剪贴板与 `asl-desktop-session` |
| [客体渲染栈](subsystems/graphics/rendering.md) | `libasl.graphics.{egl,gbm,vulkan}.so`、纯原生 Vulkan 驱动分包、MobileGlues/Zink 与 Box64 隔离 |
| [音频系统](subsystems/media/audio.md) | 按需单例 `AudioService`、嵌入式 PulseAudio 与 Oboe/AAudio 回放与麦克风采集 |
| [硬件视频编解码](subsystems/media/codec.md) | 单例 `CodecService`、`/dev/video32` 硬解、`/dev/video33` 硬编、VA-API 与**权威 `AhbPool` 协议** |
| [摄像头子系统](subsystems/media/camera.md) | 单例 `CameraService`、CameraX `/dev/video0..N`、确定性 CPU/AHB 选路与多路扇出 |
| [虚拟蓝牙](subsystems/devices/bluetooth.md) | 单例 `BluetoothService`、公开 Android SDK + BlueZ LGPL 与 `AF_BLUETOOTH` 多协议支持 |
| [USB 原始设备直通](subsystems/devices/usb.md) | Sentry 内置 `UsbHostSession`、直接透传（不中转）的 `usbdevfs` FD 交付与动态 sysfs/udev/uevent |
| [虚拟 TPM 2.0](subsystems/devices/tpm.md) | 每容器 `TpmService`、`libtpms`、AndroidKeyStore TEE 静态加密与热快照 |
| [宿主加速推理](subsystems/inference/overview.md) | 单例 `InferenceService`、KServe v2 gRPC、ORT `IoBinding` 零拷贝、`SessionPool` 与 NPU SPI |

#### D. 宿主机开发者工具（`devtools/`）

| 文档 | 一句话职责 |
|---|---|
| [devtools 总览](subsystems/devtools/overview.md) | 跨平台 Fat APE 宿主 CLI、`docker`/`runsc`/`display` 命令参考与 `DevToolsProvider` |
| [接入协议与流控](subsystems/devtools/protocol.md) | `/attach` 冷启动重绑、双向 h2c gRPC 流、跨进程端点注册与取消边界 |

### 4. 开发与构建（`development/`）

| 文档 | 一句话职责 |
|---|---|
| [构建指南](development/building.md) | 全仓单一 Bazel 9 + RBE 构建、Android Studio 扁平桥接、产物路径与分包分发边界 |
| [质量检查与门禁](development/quality.md) | **权威质量门**（`bazel test --build_tests_only //...`）、域聚合静态检查、二进制/APK 审计与 CI |
| [第三方依赖管理](development/third-party.md) | 外部依赖单一来源铁律、三层锁文件索引与 AGPL §7 / LGPL / BSD 许可隔离 |
| [上游子模块分支与补丁维护](development/forks.md) | 6 个只读 fork 子模块的树内接缝主题、树外边界与升级流程 |

### 5. 测试与验证（`testing/`）

| 文档 | 一句话职责 |
|---|---|
| [测试与工具索引](testing/overview.md) | 设备规则、测试层次、`//tests/device` 编排命令、`runsc` 回归与 `tests/` 套件目录 |
| [验收契约](testing/validation.md) | 同产物验收门槛（255/259 基线）、核心/内核/扩展/decorfs 定点检查清单与已知问题 |
| [外部上游一致性套件](testing/conformance.md) | gVisor ARM64/x64 系统调用、Box64/Box32 与 Wine 11、Linux `ntsync` 三套外部测试接入协议 |
| [性能测量方法](testing/performance.md) | 优化分析必需证据（`AGENTS.md` 规范）、分层对照口径、测量条件与报告规范 |

### 6. 真机验收与性能结果（`results/`）

本目录只保留写明了测试设备、构建变体、源码提交与测试方法的现行实测数据和覆盖缺口；原始样本保存在被 Git 忽略的 `tests/build/reports/`。

| 文档 | 一句话职责 |
|---|---|
| [验收结果](results/acceptance.md) | ARM64 gVisor 基线、Box64、16 KiB/4 KiB 双页兼容、Wine 11、推理与 `ntsync` 最新结果 |
| [普通程序执行成本](results/shim.md) | ARM64/x64 公开计算基准、系统调用往返、库调用与 PMU 成本归因 |
| [文件操作成本](results/filesystem.md) | decorfs 宿主存储层与 Sentry VFS `Shared`/`Exclusive` 真机微基准 |
| [GPU 渲染、Vulkan、Zink 与 Box64 3D 实测](results/gpu.md) | `graphics` 9 项回归、`vkmark`/GFXBench 4.0 & 5.0、Turnip + Zink GL 4.6 与 Box64 3D 对照 |
| [原生 Linux 桌面与重负载应用长稳实测](results/desktop.md) | 三大桌面验收、2D `wl_shm`、独占 KMS 混合模式与 Firefox/Chromium/VS Code/LibreOffice 长稳 |
| [原生 ARM64 Wine 商业游戏真机实测](results/wine.md) | 魔兽争霸 III 1.24e 全屏 `2306×1080` WoW64 + D8VK + Turnip 实拍、x87/x86 影子/Sentry/音频优化 A/B 与交互验收 |
| [硬件视频编解码与摄像头零拷贝实测](results/codec.md) | `CodecService` 1080p60 硬解/硬编、VA-API 0 跳转码、Wayland 零拷贝录屏、缺包回退与 `CameraService` 真机闭环 |
| [音频性能与开销](results/audio.md) | AAudio MMAP Exclusive 延迟、无锁 Rewind、`memfd + srbchannel` A/B 与空闲归零 |
| [网络性能与开销](results/network.md) | `hostinet`、`sandbox`、`netring` 网桥与端口发布 7 路径吞吐/延迟与分进程 CPU 归因 |

### 附录与待办

- [Rosetta 看板娘与视觉设定](assets/mascot.md)：对外旗舰 App 视觉形象、色板与构建/文档素材归属边界。
- [剩余真机验证盲区（`docs/todo/`）](todo/media-and-platform-gaps.md)：尚待在对应真机上补测并回填到 `docs/results/` 的 4 项验证盲区（全部补齐后删除）。
- [潜在可封装 Android 子系统清单（`docs/todo/`）](todo/android-subsystems.md)：面向未 Root 普通 App UID 的 10 个专题独立实现 Unit、权限/风险与推荐落地优先级。

> 仓库协作规约与提交标准见 [AGENTS.md](../AGENTS.md)。
