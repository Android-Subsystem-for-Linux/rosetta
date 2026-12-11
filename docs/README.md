# Rosetta 文档中心

Rosetta（Android Subsystem for Linux，ASL）在普通 Android 应用进程内运行 `arm64` 与 `x86_64` Linux 程序、容器、桌面图形与音频，无需 root 或硬件虚拟化。文档按**六层结构**组织，从零基础运行到子系统源码契约与真机性能数据逐层展开；遇到陌生缩写可随时查[术语表](guide/glossary.md)。

## 按目标快速导航

| 你的目标 | 推荐阅读路径 |
|---|---|
| 第一次在手机上跑容器、桌面或音频 | [运行指南](guide/running.md) → [常见问题](guide/troubleshooting.md) |
| 判断自己的 Linux 软件能否运行 | [已知限制](architecture/overview.md#已知限制) → [内核能力](subsystems/kernel/capabilities.md) → [x64 兼容层](subsystems/execution/x64-compat.md) → [验收结果](results/acceptance.md) |
| 快速看懂全局架构与目录分工 | [总体架构](architecture/overview.md) → [模块职责](architecture/modules.md) → [App 与启动架构](architecture/app-ui.md) → [数据目录布局](architecture/storage-layout.md) |
| 了解图形、桌面渲染与音频的开销和瓶颈 | [图形与桌面真机性能](results/graphics-and-desktop.md) · [音频真机性能](results/audio.md) · [普通程序成本](results/shim.md) · [文件操作成本](results/filesystem.md) |
| 拉代码、编译 APK 与改代码提交 | [构建指南](development/building.md) → [质量门禁](development/quality.md) → [测试与工具索引](testing/overview.md) |
| 深入某个具体子系统的接口与实现 | 直接跳至下方第 3 层[核心子系统](#3-核心子系统subsystems)对应专题 |

```mermaid
flowchart TB
    L1["1. guide<br/>上手运行 · 排错 · 术语"] --> L2["2. architecture<br/>全局架构 · 模块 · UI · 存储 · 安全"]
    L2 --> L3["3. subsystems<br/>8 大子系统设计与契约"]
    L2 --> L4["4. development<br/>Bazel 构建 · 质量门 · Proto · 依赖与 Fork"]
    L4 --> L5["5. testing<br/>测试矩阵 · 验收契约 · 性能方法"]
    L5 --> L6["6. results<br/>验收成绩 · 指令/文件/图形/音频真机实测"]
```

---

## 1. 快速上手（`guide/`）

面向新用户与排错场景，不假设了解内部实现。

| 文档 | 内容摘要 |
|---|---|
| [运行指南](guide/running.md) | 设备条件、安装 APK、Docker CLI（含显示/音频）与底层 `devtools runsc` 运行步骤 |
| [常见问题](guide/troubleshooting.md) | 连接、启动、权限、图形、音频与容器运行期高频故障排查 |
| [术语表](guide/glossary.md) | Supervisor、Role、Sentry、Executor、decorfs、shim、xta64、Tier 1/2 等核心术语 |

---

## 2. 全局架构（`architecture/`）

先建立心智模型：进程如何分层、仓库模块如何划分、App 与磁盘数据如何组织、安全边界在哪里。

| 文档 | 内容摘要 |
|---|---|
| [总体架构](architecture/overview.md) | 五大 Worker 角色、进程树、ARM64/x64 执行链路、跨语言边界、命名约定与已知限制 |
| [模块职责](architecture/modules.md) | 顶层目录与 Bazel 包分工、依赖方向、KSP2/UniFFI/gobind 代码生成归属 |
| [App 与启动架构](architecture/app-ui.md) | `StartupEngine` DAG、Arcane WebView、`DisplayActivity` 桌面交互、启动页与 Baseline Profile |
| [应用数据目录与存储布局](architecture/storage-layout.md) | `<filesDir>`、`<cacheDir>`、`<codeCacheDir>`、`supervisor.db` 与各子系统目录所有权 |
| [安全模型](architecture/security.md) | 同 UID 信任边界、轻量 seccomp 策略、网络与挂载隔离边界 |

---

## 3. 核心子系统（`subsystems/`）

按 8 个独立工程域组织，记录现行设计、协议契约与不变量。

### 3.1 进程与 Worker 框架（`subsystems/workers/`）

| 文档 | 内容摘要 |
|---|---|
| [角色与 Factory](subsystems/workers/roles.md) | `Role` / `RoleFactory` SPI 扩展模型与 5 类角色（`engine`/`audio`/`sentry`/`executor`/`display`） |
| [管理与身份](subsystems/workers/management.md) | `SupervisorService`、`WorkerTree`、命名 Worker、常驻与领养规则、纯挂起管理链 |
| [生命周期与级联停止](subsystems/workers/lifecycle.md) | 启动、连接、死亡观察、`retainSelf`、父死子停级联回收与重连协议 |
| [空闲 executor 复用](subsystems/workers/executor-pool.md) | 自适应空闲池（上限 4、45 s/90 s 淘汰）、进程显示名与组件压力 `trim` 回收 |

### 3.2 跨进程与跨语言通信（`subsystems/ipc/`）

| 文档 | 内容摘要 |
|---|---|
| [Binder 与共享字节流](subsystems/ipc/binder.md) | `ISupervisor`/`IWorker`/`ISentry`/`IDisplay`/`ParcelCancellableContinuation` 异步挂起与 `SharedByteStream` 零拷贝流 |
| [跨语言原生绑定](subsystems/ipc/native-bindings.md) | Kotlin ↔ Go（`gobind` + `goasync`）与 Kotlin ↔ Rust（UniFFI `0.33.0` Tokio 异步绑定） |
| [Executor 通道](subsystems/ipc/executor-channel.md) | Executor 三 FD 引导、D-Bus（`ExecutorControl`）控制调用与中断/终止信号 pipe |
| [映射文件协议与闲置缓存](subsystems/ipc/mapping-files.md) | Sentry ↔ Executor 映射 FD 交付协议、闲置 FD 缓存与安全回收 |

### 3.3 用户态内核与运行时（`subsystems/kernel/`）

| 文档 | 内容摘要 |
|---|---|
| [内核能力与虚拟设备](subsystems/kernel/capabilities.md) | 命名空间、cgroup、TTY、virtgpu、`/dev/shim`、`/dev/ntsync`、`/dev/video0` 等设备支持矩阵 |
| [运行时资源与 rootfs](subsystems/kernel/assets-and-rootfs.md) | APK `assets/mnt/` 1:1 只读挂载至 `/mnt/asl/`、隐身 `.metadata`、AppFuse 与 rootfs 约定 |
| [容器网络](subsystems/kernel/network.md) | netstack、bridge、端口发布、内嵌 DNS 与 Android 宿主网络适配 |
| [内存文件](subsystems/kernel/memory.md) | `memfd` 分配模型、代码内存与跨进程生命周期 |
| [NT 同步设备](subsystems/kernel/ntsync.md) | `/dev/ntsync` 对象模型、等待原语与 checkpoint 支持 |
| [Checkpoint 与 Restore](subsystems/kernel/checkpoint.md) | 容器状态保存、镜像导出与在新 Sentry 中的恢复链路 |
| [systrap 副本](subsystems/kernel/systrap.md) | `runtime/core/sentry` 内托管 systrap 平台的偏离审计与上游同步边界 |
| [Android 宿主兼容层](subsystems/kernel/hostcompat.md) | `pkg/hostcompat` 封装的 Bionic/Android 内核行为差异（statx、membarrier、I/O） |

### 3.4 容器引擎（`subsystems/engine/`）

| 文档 | 内容摘要 |
|---|---|
| [容器引擎](subsystems/engine/overview.md) | `engine` 常驻 Worker 内的 `dockerd` + 内嵌 `containerd`、Docker API、解层、task 运行时与网络 |

### 3.5 文件系统与元数据（`subsystems/storage/`）

| 文档 | 内容摘要 |
|---|---|
| [decorfs 概览与语义](subsystems/storage/overview.md) | 用户态宿主 VFS 能力边界、虚拟所有权、DAC 临时权限适配与硬链接模拟（l2s） |
| [decorfs 内部架构](subsystems/storage/internals.md) | `filesystem/` 持久化存储布局、并发协调锁层次与崩溃恢复协议 |
| [decorfs 原生 VFS 实现](subsystems/storage/implementation.md) | Sentry 进程内直接挂载的 VFS 路径、dentry/inode 缓存与锁规则 |

### 3.6 指令翻译与 x64 兼容（`subsystems/execution/`）

| 文档 | 内容摘要 |
|---|---|
| [shim 执行端概览](subsystems/execution/overview.md) | Rust DBT 架构：A64/x64 前端、IR、发射、运行时与安全边界 |
| [代码生成](subsystems/execution/codegen.md) | 寄存器契约、访存与地址窗口、系统指令、控制流分派与目标 CPU 特性 |
| [故障与中断恢复](subsystems/execution/recovery.md) | 精确架构状态恢复、信号与异步 pipe 通知的逐 PC 恢复机制 |
| [Hosted 执行](subsystems/execution/hosted.md) | Executor 与 Sentry 的线程创建、入口切换、syscall 交接与上下文往返 |
| [缓存与代码一致性](subsystems/execution/cache-and-coherence.md) | 源码取码、L1 内存区、L2 持久磁盘缓存（`code_cache/shim/`）与跳转表自修改一致性 |
| [x64 兼容层（Box64 + xta64 + `/dev/shim`）](subsystems/execution/x64-compat.md) | `binfmt` 引导、Box64 ELF 装载/库 wrapping、跨 ISA 调用与 `/dev/shim` 执行接口 |
| [x64 前端指令语义](subsystems/execution/x64-frontend.md) | 控制流/延迟标志、整数、内存序（`STRONGMEM=0`）与原子、SSE/x87 浮点与 SIMD 向量 |

### 3.7 图形、桌面、视频与音频（`subsystems/media/`）

| 文档 | 内容摘要 |
|---|---|
| [图形与媒体总体架构](subsystems/media/architecture.md) | `DisplayRole`、多线程 Kumquat GPU、`libgfxstream_backend.so` 与 Tier 1/2 原生呈现管线 |
| [Wayland 协议与桌面会话](subsystems/media/wayland.md) | 纯 Rust Wayland Server（32 项协议）、内置浮动/平铺窗口管理器与纯 Rust SSD、`xwayland-satellite` 无根 X11、`asl-desktop-session` 与嵌套合成器边界 |
| [客体渲染栈](subsystems/media/rendering.md) | `libasl-{egl,gbm,gles,vulkan}.so`、Mesa Zink、MobileGlues、Box64 x64 隔离与零 `DF_STATIC_TLS` 门禁 |
| [硬件视频解码](subsystems/media/video.md) | `VideoServer`、Android `MediaCodec` + `AImageReader` 零拷贝管线与客体 V4L2/VA-API 驱动 |
| [音频系统](subsystems/media/audio.md) | `AudioRole` 常驻进程、嵌入式 PulseAudio 17.0、Oboe/AAudio Fast Track、SPSC 环与焦点状态机 |

### 3.8 宿主机开发者工具（`subsystems/devtools/`）

| 文档 | 内容摘要 |
|---|---|
| [devtools 总览](subsystems/devtools/overview.md) | 跨平台 Fat APE（Cosmopolitan Python + `uv`）、`devtools docker`/`runsc` 命令与 `DevToolsProvider` |
| [接入协议与流控](subsystems/devtools/protocol.md) | `/attach` 冷启动重绑、`RunscEdge.Attach` 双向 h2c gRPC 流、参数、stdio 与取消语义 |

---

## 4. 开发与构建（`development/`）

面向仓库开发者：环境搭建、Bazel 规则、代码门禁、契约生成与第三方依赖维护。

| 文档 | 内容摘要 |
|---|---|
| [构建指南](development/building.md) | 全仓库单一 Bazel 构建、BuildBuddy RBE、Android Studio 桥接、16 KB 对齐、发布包与贡献约定 |
| [质量门禁与审计](development/quality.md) | `bazel test --build_tests_only //...` 全语言 Lint/单测、ELF API 29/16 KB 审计与 APK 产物门禁 |
| [Protobuf 生成](development/protobuf.md) | `contracts/proto/` 单一 schema 源与 Go/Kotlin/Python/Rust 多语言生成规则 |
| [第三方依赖管理](development/third-party.md) | `MODULE.bazel` 固定版本叠加层、预编译工具链、只读子模块与单一来源门禁 |
| [上游子模块分支与补丁维护](development/forks.md) | gVisor、moby/buildkit/platforms/sys、Arcane、MobileGlues 与 gfxstream 的 `rosetta` 补丁系列及升级流程 |

---

## 5. 测试与验证（`testing/`）

说明怎样设计、运行和复现每一层验证，不包含过时成绩。

| 文档 | 内容摘要 |
|---|---|
| [测试与工具索引](testing/overview.md) | 宿主单测、设备规则、`//tools/device` 工具集与各子系统验证入口 |
| [统一验收契约](testing/validation.md) | 进程/Worker、音频、显示、内核、执行与安全模型的验收检查项 |
| [性能测量方法](testing/performance.md) | 分层对照口径、优化分析必需证据、设备条件与报告规范 |
| [gVisor 上游测试接入](testing/upstream-tests.md) | `release-20261207.0` 目标分片、超时口径、隔离执行器与比较器规则 |
| [Box64 官方测试验证](testing/x64-validation.md) | x86_64 官方测试集的原测试件保留规则、对照运行与判定口径 |
| [ntsync 设备测试](testing/ntsync-validation.md) | Linux 原版 `ntsync` 测试件构建、TAP 覆盖核对与性能口径 |

---

## 6. 真机验收与性能结果（`results/`）

仅保留注明设备、产物类型、源码提交与测量方法的现行实测数据与覆盖缺口；原始日志留在被忽略的 `tests/build/reports/`。

| 文档 | 内容摘要 |
|---|---|
| [验收结果](results/acceptance.md) | ARM64 gVisor syscall baseline、x86_64 Box64 官方测试集与静态门禁最新结果 |
| [普通程序指令执行成本](results/shim.md) | ARM64 与 x64 普通程序相对原生/原版 Box64 的分层执行开销 |
| [文件操作成本](results/filesystem.md) | decorfs 元数据与读写操作相对原生的真机测量结果 |
| [图形、桌面渲染与硬件解码性能](results/graphics-and-desktop.md) | 静态/动态资源开销、Tier 1（`ASurfaceControl`）vs Tier 2（EGL）真机 A/B、2D/3D、嵌套 `labwc` 与硬件解码数据 |
| [音频性能与资源开销](results/audio.md) | 空闲待机零唤醒/零轨开销、AAudio Fast Track 延迟与 1～4 路并发混音 CPU/内存伸缩实测 |

---

> 仓库协作规则、提交规范与模块约定见根目录 [AGENTS.md](../AGENTS.md)。`docs/todo/` 仅用于临时存放进行中任务的代理上下文，完成后随提交删除。
