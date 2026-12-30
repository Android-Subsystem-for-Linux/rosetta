# Rosetta 文档中心

**Rosetta（Android Subsystem for Linux，ASL）在普通现代 Android 应用内运行未修改的 `arm64`、`x86`、`x86_64` Linux 容器与原生 ARM64 Wine 载荷，无需 root、KVM 或 ADB。** 全仓共 **58 篇**正式工程文档，按**六层渐进阅读路径**组织，遵循“一个事实只在一处维护、其余页面链接引用”的单一事实源原则；陌生缩写可随时查[术语表](guide/glossary.md)。

```mermaid
flowchart LR
    L1["1. 上手运行 · guide/"] --> L2["2. 全局心智 · architecture/"]
    L2 --> L3["3. 子系统专题 · subsystems/"]
    L2 --> L4["4. 开发构建 · development/"]
    L4 --> L5["5. 测试验收 · testing/"]
    L5 --> L6["6. 真机实测 · results/"]
```

## 按角色选择阅读路线

| 你的目标 | 建议顺序 |
|---|---|
| **在手机或电脑上跑容器、桌面与硬件扩展** | [运行指南](guide/running.md) → [能力标签速查](guide/running.md#容器能力开关devasl-标签) → [排查问题](guide/troubleshooting.md) |
| **理解全局架构、10 类角色、4 KiB/16 KiB 与边界** | [总体架构](architecture/overview.md) → [模块职责](architecture/modules.md) → [存储布局](architecture/storage-layout.md) → [安全模型](architecture/security.md) → [子页虚拟化](subsystems/execution/subpage-virtualization.md) |
| **拉源码、构建 APK/AAB 与提 PR** | [构建指南](development/building.md) → [质量检查](development/quality.md) → [测试索引](testing/overview.md) → [验收契约](testing/validation.md) |
| **评估兼容性与真机实测开销** | [已知限制](architecture/overview.md#已知限制) → [验收结果](results/acceptance.md) → [执行](results/shim.md) · [图形桌面](results/graphics-and-desktop.md) · [网络](results/network.md) · [文件](results/filesystem.md) · [音频](results/audio.md) |

---

## 1. 快速上手（`guide/`）

面向新用户与排错，不预设内部实现知识。

| 文档 | 一句话职责 |
|---|---|
| [运行指南](guide/running.md) | 设备要求、安装与提取 Fat APE、**权威 `dev.asl.*` 标签表**、Docker CLI 与 `devtools runsc` 上手 |
| [排查问题](guide/troubleshooting.md) | 按连接、引擎、图形/媒体、外设/推理与程序文件分域的故障现象速查 |
| [术语表](guide/glossary.md) | 运行、进程、通信、图形、存储与二进制翻译高频词速查 |
| [看板娘与视觉设定](guide/mascot.md) | Rosetta 旗舰 App 看板娘设定、主题色板与构建/文档素材边界 |

## 2. 全局架构（`architecture/`）

先建立心智模型，再进入具体子系统。

| 文档 | 一句话职责 |
|---|---|
| [总体架构](architecture/overview.md) | **权威 10 类角色与 14 模块（`base` + 13 Split）**、指令执行链路、跨语言边界、ASL/Rosetta 命名边界与已知限制 |
| [模块职责](architecture/modules.md) | **权威 12 顶层目录与依赖 DAG**、语言目录规范、Kotlin/Go 分层与 Bazel 512 槽清单生成 |
| [应用界面与启动](architecture/app-ui.md) | `SplitComponentFactory` 零跳转分包、三层视图栈、`:webui`、并发冷启动 DAG 与统一运行期权限 |
| [存储布局](architecture/storage-layout.md) | **权威 `<dataDir>` 唯一所有权**、`run/` 端点、`supervisor.db` 事务与崩溃清理行为 |
| [安全模型](architecture/security.md) | 同 UID 信任边界、执行线程轻量 seccomp 拒绝表、外设权限门禁与 AndroidKeyStore 加密边界 |

---

## 3. 核心子系统（`subsystems/`）

按四个架构层次自底向上组织；每篇顶部均声明经 CI 校验的 `对应代码：` 范围。

### A. 进程与跨语言通信底座（`process/` · `ipc/`）

| 文档 | 一句话职责 |
|---|---|
| [服务、进程树与管理链](subsystems/process/architecture.md) | `EmployeeService`/`EmployeeFactory` SPI、启动策略、槽位交接、Hilt 注入与动态 FGS 租约 |
| [生命周期、级联停止与复用池](subsystems/process/lifecycle.md) | 启动、`retainSelf`、Supervisor 重启认养、父死子停级联回收与自适应空闲 executor 池 |
| [Binder RPC 与共享字节通道](subsystems/ipc/binder.md) | `@BinderService` 协程 RPC、`BinderDiscovery` 无 Broker 发现与共享内存字节通道 |
| [跨语言原生绑定与契约](subsystems/ipc/native-bindings.md) | **权威 FFI 与 `contracts/` 契约索引**：`gobind`、UniFFI、NDK Binder 与 P2P D-Bus |
| [Executor 通道与映射文件](subsystems/ipc/executor-channel.md) | `IExecutor` NDK Binder 控制面、信号 pipe、映射 FD 交付与自适应闲置缓存 |

### B. 内核、引擎、存储与指令翻译（`kernel/` · `engine/` · `decorfs/` · `execution/`）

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
| [decorfs 内部实现](subsystems/decorfs/internals.md) | `AFS2`/`AFM2` 256 桶布局、无全局锁并发、两级 Scrub 修复与 `Exclusive`/`Shared` VFS 缓存 |
| [shim 执行端概览](subsystems/execution/overview.md) | Rust DBT 总体结构：A64 / x86 / x64 三前端、共享 IR、纯 Rust Helper 与能力边界 |
| [4 KiB / 16 KiB 双宿主页与子页虚拟化](subsystems/execution/subpage-virtualization.md) | **权威三层双页设计**：gVisor 相位对齐、Executor 624 MiB PTE/`AliasPool` 与 DBT Soft-MMU |
| [代码生成](subsystems/execution/codegen.md) | 寄存器契约、基址影子、直接模式访存、系统指令、控制流区域与目标 CPU 特性 |
| [故障与中断恢复](subsystems/execution/recovery.md) | 精确架构状态恢复、Helper 跳板、x86/x64 延迟标志、部分进度指令与信号处理 |
| [Hosted 执行](subsystems/execution/hosted.md) | 线程生命周期、`RunControl` 无锁许可、映射编辑暂停与关闭回收 |
| [缓存与代码一致性](subsystems/execution/cache-and-coherence.md) | 源码取码、64 MiB L1 Arena、`SHC3` L2 持久缓存、两级跳转表与自修改代码一致性 |
| [x86 / x86_64 兼容层](subsystems/execution/x64-compat.md) | `/dev/xta64` 平台中立接口、纯汇编 `interwork`、Box64/Box32 ELF 装载与库包装 |
| [原生 ARM64 Wine 仿真器](subsystems/execution/wine-compat.md) | 无 CRT 薄 PE DLL（`asl.xtajit{64,}.dll`）、ARM64EC/WoW64 热路径与 `pe_audit` |
| [x86 / x64 前端指令语义](subsystems/execution/x64-frontend.md) | 控制流与标志融合、32/64 位整数与串指令、内存序与原子访存、SSE/x87 与 SIMD 降级 |

### C. 图形显示、媒体、外设与加速推理（`graphics/` · `media/` · `devices/` · `inference/`）

| 文档 | 一句话职责 |
|---|---|
| [图形与显示架构](subsystems/graphics/architecture.md) | `GraphicsService`、虚拟 DRM/KMS、Kumquat GPU、Tier 1/2 呈现与前台显示客户端层 |
| [原生桌面、输入法与剪贴板](subsystems/graphics/desktop.md) | KMS 热插拔、`evdev`/全面屏/软键盘避让、`asl-guest-agent` 与三大原生桌面接入 |
| [客体渲染栈](subsystems/graphics/rendering.md) | `libasl.graphics.{egl,gbm,vulkan}.so`、Vulkan 驱动注入、MobileGlues/Zink 与 Box64 隔离 |
| [音频系统](subsystems/media/audio.md) | 按需单例 `AudioService`、嵌入式 PulseAudio 与 Oboe/AAudio 回放与麦克风采集 |
| [硬件视频编解码](subsystems/media/codec.md) | 单例 `CodecService`、`/dev/video32` 硬解、`/dev/video33` 硬编、VA-API 与**权威 `AhbPool` 协议** |
| [摄像头子系统](subsystems/media/camera.md) | 单例 `CameraService`、CameraX `/dev/video0..N`、确定性 CPU/AHB 选路与多路扇出 |
| [虚拟蓝牙](subsystems/devices/bluetooth.md) | 单例 `BluetoothService`、公开 Android SDK + BlueZ LGPL 与 `AF_BLUETOOTH` 多协议支持 |
| [USB 原始设备直通](subsystems/devices/usb.md) | Sentry 内置 `UsbHostSession`、零中转 `usbdevfs` FD 交付与动态 sysfs/udev/uevent |
| [虚拟 TPM 2.0](subsystems/devices/tpm.md) | 每容器 `TpmService`、`libtpms`、AndroidKeyStore TEE 静态加密与热快照 |
| [宿主加速推理](subsystems/inference/overview.md) | 单例 `InferenceService`、KServe v2 gRPC、NPU 厂商 SPI 与**权威 `dev.asl.Shm1` 零拷贝** |

### D. 宿主机开发者工具（`devtools/`）

| 文档 | 一句话职责 |
|---|---|
| [devtools 总览](subsystems/devtools/overview.md) | 跨平台 Fat APE 宿主 CLI、`docker`/`runsc`/`display` 命令参考与 `DevToolsProvider` |
| [接入协议与流控](subsystems/devtools/protocol.md) | `/attach` 冷启动重绑、双向 h2c gRPC 流、跨进程端点注册与取消边界 |

---

## 4. 开发与构建（`development/`）

| 文档 | 一句话职责 |
|---|---|
| [构建指南](development/building.md) | 全仓单一 Bazel 9 + RBE 构建、Android Studio 扁平桥接、产物路径与 **48/65 个 `.so` 清单** |
| [质量检查与门禁](development/quality.md) | **权威质量门**（`bazel test --build_tests_only //...`）、全语言静态检查、二进制/APK 审计与 CI |
| [第三方依赖管理](development/third-party.md) | 外部依赖单一来源铁律、固定版本清单与音频/上游许可发布材料 |
| [上游子模块分支与补丁维护](development/forks.md) | 8 个只读 fork 子模块（gVisor、Docker 系列、图形栈）的基线、树内补丁台账与升级流程 |

## 5. 测试与验证（`testing/`）

| 文档 | 一句话职责 |
|---|---|
| [测试与工具索引](testing/overview.md) | 设备规则、测试层次、`//tests/device` 编排命令、`runsc` 回归与 `tests/` 套件目录 |
| [验收契约](testing/validation.md) | 同产物验收门槛、核心/内核/扩展/decorfs 定点检查清单与已知未定位问题 |
| [外部上游一致性套件](testing/conformance.md) | gVisor ARM64/x64 系统调用、Box64/Box32 与 Wine 11、Linux `ntsync` 三套外部测试接入协议 |
| [性能测量方法](testing/performance.md) | 优化分析必需证据（`AGENTS.md` 规范）、分层对照口径、测量条件与报告规范 |

## 6. 真机验收与性能结果（`results/`）

仅保留注明设备、产物变体、源码提交与方法的现行实测与覆盖缺口；原始样本存于被忽略的 `tests/build/reports/`。

| 文档 | 一句话职责 |
|---|---|
| [验收结果](results/acceptance.md) | ARM64 gVisor 基线、Box64、16 KiB/4 KiB 双页兼容、Wine 11、推理与 `ntsync` 最新结果 |
| [普通程序执行成本](results/shim.md) | ARM64/x64 公开计算基准、系统调用往返、库调用与 PMU 成本归因 |
| [文件操作成本](results/filesystem.md) | decorfs 宿主存储层与 Sentry VFS `Shared`/`Exclusive` 真机微基准 |
| [图形、桌面与视频解码实测](results/graphics-and-desktop.md) | 三大桌面验收、实屏 2D/3D/Vulkan、`graphics` 9 项回归、`vkmark`/GFXBench 4.0 & 5.0 与硬件解码 |
| [音频性能与开销](results/audio.md) | AAudio MMAP Exclusive 延迟、无锁 Rewind、`memfd + srbchannel` A/B 与空闲归零 |
| [网络性能与开销](results/network.md) | `hostinet`、`sandbox`、`netring` 网桥与端口发布 7 路径吞吐/延迟与分进程 CPU 归因 |

> 仓库协作规约与提交标准见 [AGENTS.md](../AGENTS.md)。`docs/todo/` 仅存放进行中任务的代理上下文，完成后随提交删除。
