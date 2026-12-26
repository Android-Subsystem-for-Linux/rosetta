# Rosetta 文档中心

Rosetta（Android Subsystem for Linux，ASL）在普通 Android 应用进程内运行 `arm64`、`x86` 与 `x86_64` Linux 程序及原生 ARM64 Wine ARM64EC/WoW64 载荷，无需 root 或硬件虚拟化。系统涵盖容器引擎、桌面图形、音视频、摄像头、蓝牙、USB 原始设备直通、虚拟 TPM 2.0 与 KServe v2 加速推理。文档按**六层阅读路径**组织（共 **59 篇**正式文档），其中核心子系统层按**四个架构层次、十一个内聚域**自底向上排布；遇到陌生缩写可随时查[术语表](guide/glossary.md)。

## 按目标快速导航

| 你的目标 | 推荐阅读路径 |
|---|---|
| 第一次在手机上跑容器、桌面或硬件扩展 | [运行指南](guide/running.md) → [容器能力开关](guide/running.md#容器能力开关devasl-标签) → [常见问题](guide/troubleshooting.md) |
| 判断自己的 Linux / Wine 软件能否运行 | [已知限制](architecture/overview.md#已知限制) → [内核能力](subsystems/kernel/capabilities.md) → [x86 / x64 兼容层](subsystems/execution/x64-compat.md) → [Wine 仿真器](subsystems/execution/wine-compat.md) → [验收结果](results/acceptance.md) |
| 快速看懂全局架构、10 类角色与目录分工 | [总体架构](architecture/overview.md) → [模块职责](architecture/modules.md) → [App 与启动架构](architecture/app-ui.md) → [数据目录布局](architecture/storage-layout.md) |
| 了解图形、桌面、音频、网络与指令执行开销 | [图形与桌面性能](results/graphics-and-desktop.md) · [音频性能](results/audio.md) · [网络性能](results/network.md) · [普通程序成本](results/shim.md) · [文件操作成本](results/filesystem.md) |
| 了解图形显示、硬编解码、摄像头、蓝牙、USB、vTPM 与推理设计 | [图形架构](subsystems/graphics/architecture.md) · [硬件编解码](subsystems/media/codec.md) · [摄像头](subsystems/media/camera.md) · [音频](subsystems/media/audio.md) · [虚拟蓝牙](subsystems/devices/bluetooth.md) · [USB 直通](subsystems/devices/usb.md) · [虚拟 TPM](subsystems/devices/tpm.md) · [加速推理](subsystems/inference/overview.md) |
| 拉代码、编译 APK 与改代码提交 | [构建指南](development/building.md) → [质量门禁](development/quality.md) → [测试与工具索引](testing/overview.md) |
| 深入某个具体子系统的接口与实现 | 直接跳至下方第 3 层[核心子系统](#3-核心子系统subsystems34-篇)对应专题 |

```mermaid
flowchart TB
    L1["第 1 层 · guide（4 篇）<br/>上手运行 · 故障排查 · 术语 · 看板娘"] --> L2["第 2 层 · architecture（5 篇）<br/>总体架构 · 模块 · UI · 存储 · 安全"]
    L2 --> L3A["第 3 层 A · 底座（5 篇）<br/>process（2） · ipc（3）"]
    L3A --> L3B["第 3 层 B · 核心执行（17 篇）<br/>kernel（6） · engine（1） · decorfs（2） · execution（8）"]
    L3B --> L3C["第 3 层 C · 图形、媒体、外设与推理（10 篇）<br/>graphics（3） · media（3） · devices（3） · inference（1）"]
    L3B --> L3D["第 3 层 D · 宿主工具链（2 篇）<br/>devtools（2）"]
    L2 --> L4["第 4 层 · development（4 篇）<br/>Bazel 构建 · 质量门 · 三方依赖 · Fork 补丁"]
    L4 --> L5["第 5 层 · testing（6 篇）<br/>测试矩阵 · 验收契约 · 性能方法 · 专项测试"]
    L5 --> L6["第 6 层 · results（6 篇）<br/>验收成绩 · 指令/文件/图形/音频/网络实测"]
```

---

## 1. 快速上手（`guide/`，4 篇）

面向新用户与排错场景，不假设了解内部实现。

| 文档 | 内容摘要 |
|---|---|
| [运行指南](guide/running.md) | 设备要求、安装 APK、手机 App / 主机 Docker CLI、`dev.asl.*` 能力标签速查、底层 `devtools runsc` 与 x86/x64/Wine 运行 |
| [常见问题](guide/troubleshooting.md) | 连接启动、Docker Engine/WebUI、显示渲染、编解码与摄像头、音频、蓝牙/USB/vTPM、加速推理/字体/CA 与程序文件排错 |
| [术语表](guide/glossary.md) | Rosetta/ASL、Supervisor、Employee、EmployeeLaunchPolicy、ForegroundLease、Sentry、decorfs、netring、shim、xta64、Tier 1/2 等核心术语 |
| [看板娘与视觉设定](guide/mascot.md) | Rosetta 旗舰 App 看板娘官方三视图、异色瞳/金钥设计、主题色板、品牌素材归档与启动页资源边界 |

## 2. 全局架构（`architecture/`，5 篇）

先建立心智模型：10 类角色如何分层、仓库模块如何划分、App 与磁盘数据如何组织、安全与隐私边界在哪里。

| 文档 | 内容摘要 |
|---|---|
| [总体架构](architecture/overview.md) | 10 类角色分层、进程树、ARM64/x86/x64/Wine 执行链路、跨语言边界、ASL/Rosetta 命名约定与已知限制 |
| [仓库布局与模块职责](architecture/modules.md) | 12 顶层分类无环 DAG、三级目录规范、分包边界、Kotlin/Go 分层与 KSP2 512 槽生成归属 |
| [App 与启动架构](architecture/app-ui.md) | `SplitComponentFactory` 零跳转分包路由、`MainActivity` / `DisplayDashboardActivity`、显示转场、并发冷启动 DAG、宿主原生 `:webui` 与 WebView 桥接及统一运行期权限 |
| [应用数据目录与存储布局](architecture/storage-layout.md) | `<dataDir>` 下各目录唯一所有权、`run/` 全角色端点、`tpm/` 加密存储、`supervisor.db` 契约与崩溃行为 |
| [安全模型](architecture/security.md) | 同 UID 信任边界、执行线程轻量 seccomp 拒绝表、推理/CA/硬件权限门禁、AndroidKeyStore 静态加密与网络边界 |

---

## 3. 核心子系统（`subsystems/`，34 篇）

按 **4 个架构层次 × 11 个内聚子域**自底向上组织，记录现行设计、协议契约与不变量。

### A. 进程与跨语言通信底座（5 篇）

#### 3.1 多进程与 Supervisor / Employee 框架（`subsystems/process/`，2 篇）

| 文档 | 内容摘要 |
|---|---|
| [服务、进程树与管理链](subsystems/process/architecture.md) | `EmployeeService`/`EmployeeFactory` SPI、10 类服务与 `EmployeeLaunchPolicy`、虚拟槽位交接、Hilt 注入、动态 FGS 租约与调度组 |
| [生命周期、级联停止与复用池](subsystems/process/lifecycle.md) | 启动、`retainSelf`、Supervisor 重启认养与租约重放、父死子停级联回收与自适应空闲 executor 复用池 |

#### 3.2 跨进程与跨语言通信（`subsystems/ipc/`，3 篇）

| 文档 | 内容摘要 |
|---|---|
| [Binder RPC 与共享字节通道](subsystems/ipc/binder.md) | `framework/binder` 协程 Binder RPC、全量控制接口、无 Broker 服务发现与零拷贝共享字节通道 |
| [跨语言原生绑定与 Protobuf](subsystems/ipc/native-bindings.md) | Kotlin ↔ Go（双 Action `gobind` + JNA）、Kotlin ↔ Rust（UniFFI 0.33 全部 10 库 + NDK Binder）与 `contracts/` 同源生成 |
| [Executor 通道与映射文件](subsystems/ipc/executor-channel.md) | `IExecutor` NDK Binder 控制面、信号 pipe、Sentry procfs FD 压力采样与映射 FD 交付/自适应闲置缓存 |

### B. 核心容器与指令执行（17 篇）

#### 3.3 用户态内核与执行平台（`subsystems/kernel/`，6 篇）

| 文档 | 内容摘要 |
|---|---|
| [内核能力与虚拟设备](subsystems/kernel/capabilities.md) | 根挂载、宿主 UDS、虚拟 cgroup、PTY、多容器沙箱、全量扩展设备节点（含 `/dev/ntsync`）与 `memfd` 内存用量 |
| [asl 执行平台](subsystems/kernel/asl-platform.md) | `runtime/sentry/go` 原生 `platform/asl`、单一共享内存布局、亲和门铃状态机、优先级降权与自适应轮询 |
| [运行时资源与 rootfs](subsystems/kernel/assets-and-rootfs.md) | 无压缩 16 KiB EROFS 镜像、`/mnt/asl/` 只读懒挂载骨架、系统/宿主字体共享、`dev.asl.ca-certs` CA 根证书投影与 rootfs 约定 |
| [容器网络](subsystems/kernel/network.md) | `hostinet` 宿主直通、`netring` 2 MiB 共享内存网卡、NAT 网关、多网络路由绑定、端口发布与原生全类型 DNS |
| [Checkpoint 与 Restore](subsystems/kernel/checkpoint.md) | 容器状态保存、vTPM 热快照集成、镜像检查与在新 Sentry 中的恢复链路及限制 |
| [Android 宿主兼容层](subsystems/kernel/hostcompat.md) | `pkg/hostcompat` 封装的 Bionic/Android 内核行为差异（`statx`、`membarrier`、`preadv2`/`pwritev2`、`mmap_min_addr`） |

#### 3.4 容器引擎（`subsystems/engine/`，1 篇）

| 文档 | 内容摘要 |
|---|---|
| [容器引擎](subsystems/engine/overview.md) | `engine` 常驻进程内的 `dockerd` + embedded `containerd`、Docker API 隧道、`dev.asl.*` 标签装配、解层与扁平 L2 网桥 |

#### 3.5 文件系统与元数据（`subsystems/decorfs/`，2 篇）

| 文档 | 内容摘要 |
|---|---|
| [decorfs 概览与语义](subsystems/decorfs/overview.md) | 宿主 VFS 能力边界、虚拟所有权、DAC 临时权限适配、硬链接模拟（l2s）与使用限制 |
| [decorfs 内部架构与 VFS 实现](subsystems/decorfs/internals.md) | `AFS2`/`AFM2` 存储布局、无全局锁并发协调、两级 Scrub 修复与 Sentry `Exclusive`/`Shared` VFS 缓存 |

#### 3.6 指令翻译与 x86 / x64 兼容（`subsystems/execution/`，8 篇）

| 文档 | 内容摘要 |
|---|---|
| [shim 执行端概览](subsystems/execution/overview.md) | Rust DBT 架构：A64 / x86 / x64 三前端、共享 IR、纯 Rust Helper、后端发射与能力边界 |
| [代码生成](subsystems/execution/codegen.md) | 寄存器契约、基址影子、访存与地址窗口、系统指令、控制流区域与目标 CPU 特性 |
| [故障与中断恢复](subsystems/execution/recovery.md) | 精确架构状态恢复、x86/x64 延迟标志、部分进度指令与信号处理范围 |
| [Hosted 执行](subsystems/execution/hosted.md) | Executor 与 Sentry 的线程创建、映射编辑暂停、`RunControl` 无锁许可与关闭回收 |
| [缓存与代码一致性](subsystems/execution/cache-and-coherence.md) | 源码取码、L1 Arena、`SHC3` L2 持久缓存、两级跳转表与自修改/数据折叠一致性 |
| [x86 / x86_64 兼容层（Box64/Box32 + xta64 + `/dev/xta64`）](subsystems/execution/x64-compat.md) | `/dev/xta64` 接口、统一纯汇编 `interwork` 互调层、Linux `binfmt` 引导与 Box64/Box32 ELF 装载及库包装 |
| [原生 ARM64 Wine 10/11 仿真器（ARM64EC / WoW64）](subsystems/execution/wine-compat.md) | `guest/xta64/wine/` 无 CRT 薄 PE DLL（`asl.xtajit64.dll` / `asl.xtajit.dll`）、`/dev/xta64` packed/bitmap/doorbell 热路径与 `pe_audit` |
| [x86 / x64 前端指令语义](subsystems/execution/x64-frontend.md) | 控制流与原生标志融合、32 位 x86 语义、整数、内存序与跨 16 B 原子、SSE/x87 浮点与 SIMD 向量 |

### C. 图形显示、音视频、硬件外设与推理扩展（10 篇）

#### 3.7 图形与显示（`subsystems/graphics/`，3 篇）

| 文档 | 内容摘要 |
|---|---|
| [图形与显示总体架构](subsystems/graphics/architecture.md) | `GraphicsService`、虚拟 DRM/KMS、多线程 Kumquat GPU、Tier 1/2 呈现、前台显示客户端层与跨进程 AHB 互通 |
| [原生桌面、输入法与剪贴板接入](subsystems/graphics/desktop.md) | 虚拟 DRM/KMS 热插拔、`evdev`/`udev`、软键盘光标避让、`asl-guest-agent` 与 Phosh / Plasma Mobile / GNOME 原生桌面 |
| [客体渲染栈](subsystems/graphics/rendering.md) | `libasl.graphics.{egl,gbm,vulkan}.so`、Vulkan 1.1–1.4、MobileGlues / Mesa Zink、GLES 3.2、Box64 图形隔离与审计 |

#### 3.8 音视频与摄像头（`subsystems/media/`，3 篇）

| 文档 | 内容摘要 |
|---|---|
| [音频系统](subsystems/media/audio.md) | `AudioService` 按需单例、嵌入式 PulseAudio 17.0、Oboe/AAudio 输出（`asl_output`）与麦克风采集（`asl_input`） |
| [硬件视频编解码](subsystems/media/codec.md) | 独立单例 `CodecService`、Java `MediaCodec` 硬解（`/dev/video32`）、Rust NDK `AMediaCodec` 硬编（`/dev/video33`）与客体 VA-API 驱动 |
| [摄像头子系统](subsystems/media/camera.md) | 独立单例 `CameraService`、CameraX 1.7.0、`/dev/video0..N` V4L2 Capture、确定性 CPU/HW 选路与多路扇出 |

#### 3.9 硬件外设虚拟化（`subsystems/devices/`，3 篇）

| 文档 | 内容摘要 |
|---|---|
| [虚拟蓝牙（Bluetooth）](subsystems/devices/bluetooth.md) | `BluetoothService` 按需单例、公开 Android SDK 桥接、`/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH`（MGMT / GATT / RFCOMM / L2CAP） |
| [USB 原始设备直通（USB Passthrough）](subsystems/devices/usb.md) | `SentryService` 内置 `UsbHostSession`、公开 `UsbManager` 授权、同进程 `gobind` 传递内核 `usbdevfs` FD、动态 `/dev/bus/usb` + sysfs/udev 与热插拔 uevent |
| [虚拟 TPM 2.0（vTPM）](subsystems/devices/tpm.md) | `TpmService`、`libtpms`、AndroidKeyStore 硬件 TEE 静态加密、`/dev/tpm0` + `/dev/tpmrm0` 与热 checkpoint/restore |

#### 3.10 宿主硬件加速推理（`subsystems/inference/`，1 篇）

| 文档 | 内容摘要 |
|---|---|
| [宿主加速推理（KServe v2 / Triton）](subsystems/inference/overview.md) | `InferenceService` 按需单例、`split_inference` + 厂商 SPI、KServe v2 gRPC、通用 `dev.asl.Shm1` 零拷贝 `/dev/shm` 与防 `SIGBUS` 隔离 |

### D. 宿主机开发者工具（2 篇）

#### 3.11 宿主机 CLI 与接入协议（`subsystems/devtools/`，2 篇）

| 文档 | 内容摘要 |
|---|---|
| [devtools 总览](subsystems/devtools/overview.md) | 跨平台 Fat APE 宿主 CLI、`devtools docker`/`runsc`/`display` 命令参考与 `:supervisor` 内 `DevToolsProvider` |
| [接入协议与流控](subsystems/devtools/protocol.md) | `/attach` 冷启动重绑、`DevToolsEdge.Attach` 双向 h2c gRPC 流、跨进程扩展点注册、stdio 与取消语义 |

---

## 4. 开发与构建（`development/`，4 篇）

面向仓库开发者：环境搭建、Bazel 规则、代码门禁与第三方依赖维护。

| 文档 | 内容摘要 |
|---|---|
| [构建指南](development/building.md) | 全仓库单一 Bazel 构建、BuildBuddy RBE、Android Studio 桥接、单体/分包原生库 16 KB 对齐与发布包 |
| [质量门禁与审计](development/quality.md) | 全语言 Lint/单测、Qodana K2 语义分析、Android Lint 线程与策略门禁、手写 C FFI 门禁、ELF API 29/16 KB 与 APK/AAB 审计 |
| [第三方依赖管理](development/third-party.md) | `MODULE.bazel` 固定版本叠加层、预编译工具链与 Python 职责解耦、只读子模块与单一来源门禁 |
| [上游子模块分支与补丁维护](development/forks.md) | 8 个只读子模块（gVisor、moby/buildkit/platforms/sys、MobileGlues、gfxstream、Mesa）的基线与补丁清单 |

## 5. 测试与验证（`testing/`，6 篇）

说明怎样设计、运行和复现每一层验证，不包含过时成绩。

| 文档 | 内容摘要 |
|---|---|
| [测试与工具索引](testing/overview.md) | 宿主单测、设备规则、`//tests/device` Python 工具集与各子系统验证入口 |
| [统一验收契约](testing/validation.md) | 进程/Employee、显示/媒体、蓝牙/USB/vTPM、内核、存储、执行与安全模型的验收检查项 |
| [性能测量方法](testing/performance.md) | 分层对照口径、优化分析必需证据、设备条件与报告规范 |
| [gVisor 上游测试接入](testing/upstream-tests.md) | 固定 release 的目标分片、超时口径、隔离执行器与比较器规则 |
| [Box64 官方测试验证](testing/x64-validation.md) | x86 / x86_64 官方测试集的原测试件保留规则、对照运行与判定口径 |
| [ntsync 设备测试](testing/ntsync-validation.md) | Linux 原版 `ntsync` 测试件构建、TAP 覆盖核对与性能口径 |

## 6. 真机验收与性能结果（`results/`，6 篇）

仅保留注明设备、产物类型、源码提交与测量方法的现行实测数据与覆盖缺口；原始日志留在被忽略的 `tests/build/reports/`。

| 文档 | 内容摘要 |
|---|---|
| [验收结果](results/acceptance.md) | ARM64 gVisor syscall baseline、x86 / x86_64 Box64 官方测试集与专项验证最新结果 |
| [普通程序指令执行成本](results/shim.md) | ARM64 与 x64 普通程序相对原生/原版 Box64 的分层执行开销与 PMU 归因 |
| [文件操作成本](results/filesystem.md) | decorfs v2 元数据、`Exclusive`/`Shared` VFS 缓存与读写操作的真机测量结果 |
| [图形、桌面渲染与硬件解码性能](results/graphics-and-desktop.md) | 三大原生桌面实机验收、2D/3D/Vulkan、标准化图形回归、`vkmark`/GFXBench 4.0 & 5.0 与硬件解码数据 |
| [音频性能与资源开销](results/audio.md) | 空闲待机零唤醒、AAudio MMAP Exclusive 延迟、无锁 Rewind 与多路并发混音实测 |
| [网络性能与开销](results/network.md) | `hostinet` 直通、`netring` + 扁平化网桥与 `sandbox` 网关 7 路吞吐/延迟及分进程 CPU 归因实测 |

> 仓库协作规则、提交规范与模块约定见根目录 [AGENTS.md](../AGENTS.md)。`docs/todo/` 仅用于临时存放进行中任务的代理上下文，完成后随提交删除。
