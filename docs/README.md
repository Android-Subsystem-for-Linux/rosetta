# Rosetta 文档中心

Rosetta（Android Subsystem for Linux，ASL）在普通 Android 应用进程内运行 `arm64` 与 `x86_64` Linux 程序、容器、桌面图形与音频，无需 root 或硬件虚拟化。文档按**六层结构**组织（共 54 篇正式文档），从零基础运行到子系统契约与真机性能数据逐层展开；遇到陌生缩写可随时查[术语表](guide/glossary.md)。

## 按目标快速导航

| 你的目标 | 推荐阅读路径 |
|---|---|
| 第一次在手机上跑容器、桌面或音频 | [运行指南](guide/running.md) → [常见问题](guide/troubleshooting.md) |
| 判断自己的 Linux 软件能否运行 | [已知限制](architecture/overview.md#已知限制) → [内核能力](subsystems/kernel/capabilities.md) → [x64 兼容层](subsystems/execution/x64-compat.md) → [验收结果](results/acceptance.md) |
| 快速看懂全局架构与目录分工 | [总体架构](architecture/overview.md) → [模块职责](architecture/modules.md) → [App 与启动架构](architecture/app-ui.md) → [数据目录布局](architecture/storage-layout.md) |
| 了解图形、桌面渲染、音频与网络的开销和瓶颈 | [图形与桌面真机性能](results/graphics-and-desktop.md) · [音频真机性能](results/audio.md) · [网络真机性能](results/network.md) · [普通程序成本](results/shim.md) · [文件操作成本](results/filesystem.md) |
| 拉代码、编译 APK 与改代码提交 | [构建指南](development/building.md) → [质量门禁](development/quality.md) → [测试与工具索引](testing/overview.md) |
| 深入某个具体子系统的接口与实现 | 直接跳至下方第 3 层[核心子系统](#3-核心子系统subsystems30-篇)对应专题 |

```mermaid
flowchart TB
    L1["1. guide（3 篇）<br/>上手运行 · 排错 · 术语"] --> L2["2. architecture（5 篇）<br/>全局架构 · 模块 · UI · 存储 · 安全"]
    L2 --> L3["3. subsystems（30 篇）<br/>8 大子系统设计与契约"]
    L2 --> L4["4. development（4 篇）<br/>Bazel 构建 · 质量门 · 依赖与 Fork"]
    L4 --> L5["5. testing（6 篇）<br/>测试矩阵 · 验收契约 · 性能方法"]
    L5 --> L6["6. results（6 篇）<br/>验收成绩 · 指令/文件/图形/音频/网络真机实测"]
```

## 1. 快速上手（`guide/`，3 篇）

面向新用户与排错场景，不假设了解内部实现。

| 文档 | 内容摘要 |
|---|---|
| [运行指南](guide/running.md) | 设备要求、安装 APK、手机 App / 主机 Docker CLI（含显示与音频）、底层 `devtools runsc` 与 x64 运行 |
| [常见问题](guide/troubleshooting.md) | 连接启动、Docker Engine/Arcane、图形显示、音频、文件与程序高频故障排查 |
| [术语表](guide/glossary.md) | Rosetta/ASL、Boss、Employee、Trade、Sentry、Executor、decorfs、shim、xta64、Tier 1/2 等核心术语 |

## 2. 全局架构（`architecture/`，5 篇）

先建立心智模型：进程如何分层、仓库模块如何划分、App 与磁盘数据如何组织、安全边界在哪里。

| 文档 | 内容摘要 |
|---|---|
| [总体架构](architecture/overview.md) | 五大工种、进程树、ARM64/x64 执行链路、跨语言边界、命名约定与已知限制 |
| [模块职责](architecture/modules.md) | 顶层目录与 Bazel 包分工、单向依赖方向与 KSP/UniFFI/gobind 代码生成归属 |
| [App 与启动架构](architecture/app-ui.md) | 单 Activity 界面结构、并发冷启动 DAG、Arcane WebView 桥接与全屏显示交互 |
| [应用数据目录与存储布局](architecture/storage-layout.md) | `<dataDir>` 下各目录唯一所有权、`boss.db` 契约、翻译缓存与崩溃行为 |
| [安全模型](architecture/security.md) | 同 UID 信任边界、执行线程轻量 seccomp 拒绝表、网络与端口暴露边界 |

## 3. 核心子系统（`subsystems/`，30 篇）

按 8 个独立工程域组织，记录现行设计、协议契约与不变量。

### 3.1 多进程与 Boss/Employee 框架（`subsystems/process/`，2 篇）

| 文档 | 内容摘要 |
|---|---|
| [工种、进程树与管理链](subsystems/process/architecture.md) | `Trade`/`TradeFactory` SPI、5 类工种、Linux 进程显示名、调度组、命名 Employee 与常驻/认养规则 |
| [生命周期、级联停止与复用池](subsystems/process/lifecycle.md) | 启动、死亡观察、`retainSelf`、父死子停级联回收、重连协议与自适应空闲 executor 复用池 |

### 3.2 跨进程与跨语言通信（`subsystems/ipc/`，3 篇）

| 文档 | 内容摘要 |
|---|---|
| [Binder RPC 与共享字节通道](subsystems/ipc/binder.md) | `framework/binder`（`@BinderService` + `BinderReplyRouter`）、`Boss`/`EmployeeControl`/`EngineControl`/`SentryControl`/`DisplayControl`/`IExecutor` 与 `SharedReadableChannel`/`SharedWritableChannel` |
| [跨语言原生绑定与 Protobuf](subsystems/ipc/native-bindings.md) | Kotlin ↔ Go（`gobind` + `goasync`）、Kotlin ↔ Rust（UniFFI + NDK Binder）与 `contracts/proto/` 多语言生成 |
| [Executor 通道与映射文件](subsystems/ipc/executor-channel.md) | `IExecutor` NDK Binder 控制面、信号 pipe、Sentry procfs FD 压力采样与映射 FD 交付/闲置缓存 |

### 3.3 用户态内核与运行时（`subsystems/kernel/`，8 篇）

| 文档 | 内容摘要 |
|---|---|
| [内核能力与虚拟设备](subsystems/kernel/capabilities.md) | 命名空间、cgroup、TTY、virtgpu、`/dev/shim`、`/dev/video0`、`/dev/tpm*`、内存文件（`memfd`）与 `/dev/ntsync` |
| [虚拟 TPM 2.0（vTPM）](subsystems/kernel/tpm.md) | `TpmTrade`、`libtpms`、AndroidKeyStore 硬件 TEE 静态加密、`/dev/tpm0` + `/dev/tpmrm0` 与热 checkpoint/restore |
| [虚拟蓝牙（Bluetooth）](subsystems/kernel/bluetooth.md) | `BluetoothTrade`、公开 Android SDK 桥接、`/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH`（MGMT 1.19 / L2CAP / ATT / SDP / RFCOMM） |
| [运行时资源与 rootfs](subsystems/kernel/assets-and-rootfs.md) | APK `assets/mnt.erofs` 16 KiB EROFS 镜像、上游 gVisor `fsimpl/erofs` 只读挂载至 `/mnt/asl/`、AppFuse 与 rootfs 约定 |
| [容器网络](subsystems/kernel/network.md) | netstack、bridge、NAT 网关、端口发布、内嵌 DNS 与 Android 宿主网络适配 |
| [Checkpoint 与 Restore](subsystems/kernel/checkpoint.md) | 容器状态保存、镜像导出与在新 Sentry 中的恢复链路 |
| [asl 执行平台](subsystems/kernel/asl-platform.md) | `runtime/core/sentry` 原生 `platform/asl`、单一共享内存布局、亲和门铃状态机与自适应轮询 |
| [Android 宿主兼容层](subsystems/kernel/hostcompat.md) | `pkg/hostcompat` 封装的 Bionic/Android 内核行为差异（statx、membarrier、I/O） |

### 3.4 容器引擎（`subsystems/engine/`，1 篇）

| 文档 | 内容摘要 |
|---|---|
| [容器引擎](subsystems/engine/overview.md) | `engine` 常驻 Employee 内的 `dockerd` + 内嵌 `containerd`、Docker API 隧道、解层与 task 运行时 |

### 3.5 文件系统与元数据（`subsystems/storage/`，2 篇）

| 文档 | 内容摘要 |
|---|---|
| [decorfs 概览与语义](subsystems/storage/overview.md) | 宿主 VFS 能力边界、虚拟所有权、DAC 临时权限适配与硬链接模拟（l2s） |
| [decorfs 内部架构与 VFS 实现](subsystems/storage/internals.md) | `AFS2`/`AFM2` 存储布局、无全局锁并发协调、两级 Scrub 修复与 Sentry `Exclusive` VFS 缓存 |

### 3.6 指令翻译与 x64 兼容（`subsystems/execution/`，7 篇）

| 文档 | 内容摘要 |
|---|---|
| [shim 执行端概览](subsystems/execution/overview.md) | Rust DBT 架构：A64/x64 前端、IR、发射、运行时与安全边界 |
| [代码生成](subsystems/execution/codegen.md) | 寄存器契约、访存与地址窗口、系统指令、控制流分派与目标 CPU 特性 |
| [故障与中断恢复](subsystems/execution/recovery.md) | 精确架构状态恢复、信号与异步 pipe 通知的逐 PC 恢复机制 |
| [Hosted 执行](subsystems/execution/hosted.md) | Executor 与 Sentry 的线程创建、入口切换、syscall 交接与上下文往返 |
| [缓存与代码一致性](subsystems/execution/cache-and-coherence.md) | 源码取码、L1 内存区、L2 持久磁盘缓存（`code_cache/shim/`）与跳转表自修改一致性 |
| [x64 兼容层（Box64 + xta64 + `/dev/shim`）](subsystems/execution/x64-compat.md) | `binfmt` 引导、Box64 ELF 装载/库包装、跨 ISA 调用与 `/dev/shim` 执行接口 |
| [x64 前端指令语义](subsystems/execution/x64-frontend.md) | 控制流/延迟标志、整数、内存序与原子、SSE/x87 浮点与 SIMD 向量 |

### 3.7 图形、桌面、视频、摄像头与音频（`subsystems/media/`，6 篇）

| 文档 | 内容摘要 |
|---|---|
| [图形与媒体总体架构](subsystems/media/architecture.md) | `DisplayTrade`、独占虚拟 DRM/KMS、4 节点 `evdev`、多线程 Kumquat GPU、跨进程 AHB 池与 Tier 1/2 原生呈现 |
| [原生桌面、输入法与剪贴板接入](subsystems/media/wayland.md) | 虚拟 DRM/KMS + `evdev`/`udev` 热插拔、`asl-guest-agent`（Phosh / Plasma Mobile / GNOME Shell / XIM）与桌面会话 |
| [客体渲染栈](subsystems/media/rendering.md) | `libasl.graphics.{egl,gbm,vulkan}.so`、Mesa Zink、MobileGlues、Box64 x64 隔离与静态 TLS 门禁 |
| [硬件视频编解码](subsystems/media/video.md) | 独立 `CodecTrade`、Java `MediaCodec` 硬解（`/dev/video32`）、Rust NDK `AMediaCodec` 硬编（`/dev/video33`）与 `guest/codec/vaapi` |
| [摄像头子系统](subsystems/media/camera.md) | 独立 `CameraTrade`、CameraX 1.7.0、`/dev/video0..N` V4L2 Capture、确定性 CPU/HW 选路与多路扇出 |
| [音频系统](subsystems/media/audio.md) | `AudioTrade` 常驻进程、嵌入式 PulseAudio 17.0、Oboe/AAudio Fast Track 输出（`asl_output`）与麦克风采集（`asl_input`） |

### 3.8 宿主机开发者工具（`subsystems/devtools/`，2 篇）

| 文档 | 内容摘要 |
|---|---|
| [devtools 总览](subsystems/devtools/overview.md) | 跨平台 Fat APE 宿主 CLI、`devtools docker`/`runsc`/`display` 命令与 `:boss` 内 `DevToolsProvider` |
| [接入协议与流控](subsystems/devtools/protocol.md) | `/attach` 冷启动重绑、`DevToolsEdge.Attach` 双向 h2c gRPC 流、跨进程扩展点注册、stdio 与取消语义 |

## 4. 开发与构建（`development/`，4 篇）

面向仓库开发者：环境搭建、Bazel 规则、代码门禁与第三方依赖维护。

| 文档 | 内容摘要 |
|---|---|
| [构建指南](development/building.md) | 全仓库单一 Bazel 构建、BuildBuddy RBE、Android Studio 桥接、16 KB 对齐与发布包 |
| [质量门禁与审计](development/quality.md) | 全语言 Lint/单测、Detekt 类型解析、手写 C FFI 门禁、ELF API 29/16 KB 与 APK 审计 |
| [第三方依赖管理](development/third-party.md) | `MODULE.bazel` 固定版本叠加层、预编译工具链、只读子模块与单一来源门禁 |
| [上游子模块分支与补丁维护](development/forks.md) | gVisor、moby/buildkit/platforms/sys、Arcane、MobileGlues、gfxstream 与 Mesa 补丁维护 |

## 5. 测试与验证（`testing/`，6 篇）

说明怎样设计、运行和复现每一层验证，不包含过时成绩。

| 文档 | 内容摘要 |
|---|---|
| [测试与工具索引](testing/overview.md) | 宿主单测、设备规则、`//tools/device` 工具集与各子系统验证入口 |
| [统一验收契约](testing/validation.md) | 进程/Employee、音频、显示、内核、执行与安全模型的验收检查项 |
| [性能测量方法](testing/performance.md) | 分层对照口径、优化分析必需证据、设备条件与报告规范 |
| [gVisor 上游测试接入](testing/upstream-tests.md) | 固定 release 的目标分片、超时口径、隔离执行器与比较器规则 |
| [Box64 官方测试验证](testing/x64-validation.md) | x86_64 官方测试集的原测试件保留规则、对照运行与判定口径 |
| [ntsync 设备测试](testing/ntsync-validation.md) | Linux 原版 `ntsync` 测试件构建、TAP 覆盖核对与性能口径 |

## 6. 真机验收与性能结果（`results/`，6 篇）

仅保留注明设备、产物类型、源码提交与测量方法的现行实测数据与覆盖缺口；原始日志留在被忽略的 `tests/build/reports/`。

| 文档 | 内容摘要 |
|---|---|
| [验收结果](results/acceptance.md) | ARM64 gVisor syscall baseline、x86_64 Box64 官方测试集与静态门禁最新结果 |
| [普通程序指令执行成本](results/shim.md) | ARM64 与 x64 普通程序相对原生/原版 Box64 的分层执行开销 |
| [文件操作成本](results/filesystem.md) | decorfs 元数据与读写操作相对原生的真机测量结果 |
| [图形、桌面渲染与硬件解码性能](results/graphics-and-desktop.md) | 资源开销、Tier 1 vs Tier 2 真机 A/B、2D/3D、嵌套合成器与硬件解码数据 |
| [音频性能与资源开销](results/audio.md) | 空闲待机零唤醒开销、AAudio Fast Track 延迟与多路并发混音实测 |
| [网络性能与开销](results/network.md) | `hostinet` 直通、`netring` + 扁平化网桥与 `sandbox` 网关 7 路吞吐/延迟及分进程 CPU 归因实测 |

> 仓库协作规则、提交规范与模块约定见根目录 [AGENTS.md](../AGENTS.md)。`docs/todo/` 仅用于临时存放进行中任务的代理上下文，完成后随提交删除。
