# 总体架构

[文档目录](../README.md) · [模块职责](modules.md) · [应用界面与启动](app-ui.md) · [存储布局](storage-layout.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**Rosetta 在一个普通 Android 应用里运行 Linux 容器（含完整的容器引擎、2D/3D/Vulkan 图形与桌面、硬件视频解码与多容器混音音频），不需要宿主 root、硬件虚拟化或系统修改。** gVisor 的 Sentry 提供 Linux 内核语义；Rust 执行端 shim 把 guest 指令翻译成 A64 机器码，在 Android AMS 管理的普通进程里执行。x86_64 程序经 xta64 运行：Box64 的兼容层负责装载、动态链接、库包装与 ABI，所有 x64 指令由 shim 直接执行。

guest 是容器内运行的 Linux 程序，host 是承载它的 Android 系统。Sentry 是 gVisor 的用户态内核，处理系统调用、进程、内存与文件系统。executor 是执行 guest 指令的 Employee 进程，内部的 shim 做动态二进制翻译（DBT）。

## 进程与工种

```mermaid
flowchart TB
    CLI["宿主机 devtools runsc"] -->|"content read /attach"| Edge["DevToolsProvider<br/>（:boss 进程）"]
    CLI <-->|"h2c gRPC"| Edge
    Docker["宿主机 docker CLI"] -->|"devtools docker 隧道"| Eng["engine Employee<br/>dockerd + containerd"]
    UI["App 界面<br/>MainActivity · Compose"] --> Boss["Boss<br/>Employee 进程树"]
    Edge -->|"Boss"| Boss
    Boss -.->|"常驻工种"| Eng
    Boss -.->|"可选常驻"| Aud["audio Employee<br/>PulseAudio + Oboe（播放/采集）"]
    Boss -.->|"可选按需单例"| Bt["bluetooth Employee<br/>Android SDK Bluetooth"]
    Boss -.->|"可选按需单例"| Codec["codec Employee<br/>Java 硬解 · NDK 硬编"]
    Boss -.->|"可选按需单例"| Cam["camera Employee<br/>CameraX 1.7.0"]
    Edge -->|"SentryControl（顶层）"| S["Sentry Employee<br/>Linux 内核语义"]
    Eng -->|"SentryControl（子进程）"| S
    S -->|"EmployeeHost.spawn"| E["executor Employee<br/>指令执行"]
    S -.->|"可选具名子进程"| Disp["display:&lt;id&gt; Employee<br/>KMS · evdev · GPU"]
    S <-->|"asl 共享协议区"| E
    S --> F["同进程 decorfs<br/>宿主文件与虚拟属性"]
    E --> Shim["shim<br/>A64 / x64 翻译与恢复"]
    UI -.->|"DisplayControl"| Disp
```

| 工种 / 组件 | 职责 |
|---|---|
| `Boss` | Employee 进程树：创建、停止、父进程死亡时级联回收、组件压力与常驻工种；唯一的 FGS，不认识容器 |
| `DevToolsProvider` | `devtools/android` 的 CLI 接入层：运行在 `:boss` 进程复用唯一 FGS 生命周期免受 Cached App Freezer 冻结（资产下载、`/help` 与认证 gRPC 会话），不依赖 Hilt，仅经公开 Binder RPC 管理 runsc 容器 |
| `engine` | 常驻工种（`retainSelf=true`），运行 dockerd 与内嵌 containerd；每个 task 是它的一个 Sentry 子进程，见[容器引擎](../subsystems/engine/overview.md) |
| `audio` | 可选常驻工种（`retainSelf=true`），运行全局嵌入式 PulseAudio 17.0 与 Oboe AAudio 输出（`asl_output`）及麦克风采集（`asl_input`），见[音频子系统](../subsystems/media/audio.md) |
| `bluetooth` | 可选按需单例（`retainSelf=true`），基于公开 Android SDK 提供多容器蓝牙桥接（gRPC over UDS），见[虚拟蓝牙](../subsystems/kernel/bluetooth.md) |
| `codec` | 可选按需空闲退出单例（`retainSelf=true`，60 s 超时），独立承载 Java `MediaCodec` 硬解（`/dev/video32`）与 Rust NDK `AMediaCodec` 硬编（`/dev/video33`），见[硬件视频编解码](../subsystems/media/video.md) |
| `camera` | 可选按需空闲退出单例（`retainSelf=true`，60 s 超时），基于 CameraX 1.7.0 提供 `/dev/video0..N` V4L2 Capture（CPU `memfd` + HW AHB 零拷贝），见[摄像头子系统](../subsystems/media/camera.md) |
| `sentry` | 一个容器（或共享网络栈的多容器沙箱）的 gVisor Kernel（`retainSelf=true`）；同进程运行 decorfs 原生 VFS，派生 `executor` 与可选 `display`/`tpm` 子进程 |
| `display` | 可选具名子工种（`display:<containerId>`，`retainSelf=true`），运行独占虚拟 DRM/KMS 服务、`ImportedAhbStore`、`evdev` 输入集线器、`AgentBridge`、多线程 Kumquat GPU 与 `ASurfaceControl` VSYNC 呈现，见[图形与媒体架构](../subsystems/media/architecture.md) |
| `executor` | 一个 guest 地址空间，承接 `platform/asl` 的用户态指令执行；空闲时按[池化策略](../subsystems/process/lifecycle.md#空闲-executor-复用池)留在所属 sentry 复用 |

所有 Employee 都是普通应用 UID 的 Service 进程，每个进程固定一个工种。其中 `engine`、`sentry` 与 `executor` 的宿主 Linux 显示名分别设为 `dockerd`、`runsc-sandbox` 与 guest leader comm（空闲回池时切为 `swapper`），`audio` 与 `display` 保持原 AMS 组件名；所有工种的 AMS 组件名及 Boss 身份保持不变，见[进程显示名](../subsystems/process/architecture.md#linux-进程显示名)。新工种实现 `Trade` 和带 `@AutoService(TradeFactory::class)` 的 Factory 即可自动接入，见[工种、进程树与管理链](../subsystems/process/architecture.md)。

## 指令怎样执行

| 输入 | 执行路径 |
|---|---|
| arm64 Linux 程序 | Sentry 装载 ELF → shim A64 前端 → A64 机器码 |
| x86_64 Linux 程序 | Sentry 识别 ELF → xta64 装载与库兼容 → shim x64 前端 → A64 机器码 |
| x64 调用已包装的系统库 | xta64 转换调用约定 → A64 库 → shim A64 前端 |

ELF 是 Linux 可执行文件格式。shim 的组成见[执行引擎概览](../subsystems/execution/overview.md)，x64 程序的装载与 `/dev/shim` 见 [x86_64 兼容层](../subsystems/execution/x64-compat.md)。

```mermaid
sequenceDiagram
    participant C as 宿主机 devtools runsc
    participant P as DevToolsProvider (:boss)
    participant B as Boss
    participant S as sentry
    participant E as executor
    C->>P: content read /attach
    P->>C: Attach（h2c gRPC，按需 StartBoss）
    C->>P: Start 与 stdin 流
    P->>B: spawn(sentry, 容器 ID)
    P->>S: SentryControl.initialize / start
    S->>B: EmployeeHost.spawn(executor)
    B->>E: 创建并连接 Employee
    S->>E: 共享现场与队列
    E->>E: 翻译并执行
    E->>S: syscall / 缺页 / 信号
    S-->>E: 结果，继续执行
    P-->>C: stdout / stderr / Exit
```

guest 的系统调用、需要内核处理的缺页与信号由 Sentry 处理。shim 内部用于代码写保护和暂停的通知先在执行端处理；x64 系统调用还要经过 xta64 的调用约定转换。地址、TPIDR 与 syscall 的虚拟化见[代码生成](../subsystems/execution/codegen.md)，与 Sentry 的交接见 [Hosted 执行](../subsystems/execution/hosted.md)。

## 跨语言边界

| 边界 | 机制 | 契约 |
|---|---|---|
| 宿主机 CLI ↔ Android | `devtools runsc` 走 `content read /attach` 触发 `DevToolsProvider` 单条 h2c gRPC 流；`devtools docker` 经 `adb forward` HTTP/2 CONNECT 直连 `engine` | [DevTools CLI 概览](../subsystems/devtools/overview.md) · [容器引擎](../subsystems/engine/overview.md#docker-api) |
| 进程之间（Kotlin Binder RPC） | `framework/binder` `@BinderService` 声明 + KSP2 生成；`suspend fun` 走进程级单例 `BinderReplyRouter` 多路复用回包（O(1) `BinderProxy`）与双向取消；大块输出走 `SharedReadableChannel`/`SharedWritableChannel`；仅纯内存瞬时热路径同步 | [Binder RPC 协议与共享内存字节通道](../subsystems/ipc/binder.md) |
| Kotlin ↔ Go | `gomobile` + `goasync` 双向协程化；集合类与三语言结构用同源 Protobuf 批量传递 | [原生绑定边界](../subsystems/ipc/native-bindings.md#kotlin--gogomobile--goasync) |
| Kotlin ↔ Rust | `UniFFI 0.33` 统一驱动全部 8 个宿主 Rust 库：`foundation`（`libasl.foundation.so`）、`shim`（`libasl.core.shim.so`，导出 `create_executor_binder` 并经 JNA `libbinder_ndk.so` 转为 `IBinder`）、`activity-native`（`libasl.display.activity.so`）与 `tpm`（`libasl.tpm.so`）走零 Tokio 同步导出；`audio`（`libasl.audio.so`）、`codec`（`libasl.codec.so`）、`camera`（`libasl.camera.so`）与 `display`（`libasl.display.so`）走 Tokio 异步导出 | [原生绑定边界](../subsystems/ipc/native-bindings.md#kotlin--rustuniffi-033-与-aidl-ndk-binder) · [Executor 通道](../subsystems/ipc/executor-channel.md) |
| sentry ↔ executor | 引导（含移交 `/proc/self/{fd,limits}` 只读 FD 供 Sentry 直接采样 FD 压力）、线程创建、映射 FD 交付、进程名与优先级降权同步（`attach`/`createThread`/`filesUpdated`/`setProcessName`/`setProcessPriority`）统一走 `contracts/abi/executor` 的单向 `IExecutor` NDK Binder（Go/cgo ↔ Rust/cxx）；共享现场、无锁票号队列与双页映射通道走 `contracts/abi/hosted` 协议区；中断与终止走内核信号 pipe | [Executor 通道与映射文件](../subsystems/ipc/executor-channel.md) |

Protobuf schema 只在顶层 `contracts/proto/` 定义一次，Go、JVM、Python（`devtools/cli`）、Rust 均由 Bazel 在输出树同源生成，见 [Protobuf 契约与多语言生成](../subsystems/ipc/native-bindings.md#protobuf-契约与多语言生成)。

## 设计原则

| 边界 | 当前做法 |
|---|---|
| App 与框架 | App 提供界面、默认选择和业务流程；`framework/` 与 `runtime/` 提供通用运行机制，依赖方向单向由 App 指向框架，见[模块职责](modules.md) |
| 命名边界 | `ASL`（组织与内部子系统/框架/契约/guest 表面）与 `Rosetta`（对外旗舰 App 产品名与内置控制台）严格分离，见下方[内部与对外命名边界](#内部与对外命名边界) |
| 构建基础设施 | `bazel/` 工具链与规则、CI 与构建辅助脚本采用项目无关的通用命名（如 `@ndk_tools`、`@android_sdk_tools`、`buildtools.*`），不硬编码 `rosetta` 或 `asl`；产物与业务专有名由调用方显式传参 |
| Android 与进程 | Android 管理所有 Employee Service；Boss 负责创建、绑定与回收 |
| gVisor 与执行端 | Sentry 通过自研原生 `platform/asl` 与 `shim` 执行端协作，协议单源定义于 `contracts/abi/hosted`，见 [asl 执行平台](../subsystems/kernel/asl-platform.md) |
| 文件与资源 | rootfs 由调用方提供；运行时资源由统一 `Resources` 抽象只读挂载至 `/mnt/asl/`，见[运行期资产与 rootfs](../subsystems/kernel/assets-and-rootfs.md) |
| 安全 | 所有 Employee 共用应用 UID，只对执行线程安装轻量 seccomp，见[安全模型](security.md) |
| 升级 | 卸载重装、从空数据部署，不提供跨版本数据迁移与向后兼容层 |

### 内部与对外命名边界

| 维度 | 内部统一 `asl` / `ASL` | 对外旗舰 App 保留 `Rosetta` / `rosetta` |
|---|---|---|
| Kotlin 包与应用标识 | `com.github.asl.*`（`framework/`、`runtime/`、`devtools/`） | `com.github.asl.rosetta`（App 包名、`applicationId`、Provider authority） |
| 宿主原生库与 Rust crate | 点分 `.so`：`libasl.{foundation,core.shim,audio,camera,codec,display,display.activity,tpm}.so`（`libgojni.so` 受 `x/mobile` `Seq.java` 约束保持原名）；Cargo 包 `asl-*` / crate `asl_*`（执行端保留 `shim`） | 分发产物：`rosetta-{debug,release}.{apk,aab}` |
| Guest 表面与系统符号 | `/mnt/asl/`、`ASL_*`、`libasl.graphics.{egl,gbm,vulkan}.so`（`asl_drv_video.so` 受 `libva` 约定约束保持原名）、`asl-guest-agent`、`asl-oboe`、`asl_output`、`asl_input`、`asl_gfxstream_*`、`asl_adrenotools_*`、`asl-{pa,sink,source,vsync,kumquat,kq-*,ahb-*}`、`asl_syncobj`、`AslLayer-*` | —（不向客体暴露 `rosetta`） |
| 契约、标签与 CLI | Protobuf `contracts/proto/asl/`（`asl.{hosted,display,devtools,bluetooth}`）、OCI 标签 `dev.asl.*`、gRPC 头 `x-asl-token`、CLI 套接字 `~/.asl/docker.sock` / `\\.\pipe\asl-docker` 与 Docker context `asl` | 内置控制台容器 `rosetta-ui` / `rosetta/ui`、`window.rosettaBridge`、`--rosetta-*` |
| 用户可见界面与 Git 坐标 | —（不向普通 App 用户暴露 `asl`） | App 名称/图标/Compose 与 Arcane WebUI 文案；仓库名、`go.mod` 模块路径、fork 分支名 `rosetta` |

## 已知限制

| 限制 | 影响 |
|---|---|
| 只支持 4 KiB 页设备 | 16 KiB 页内核的设备不能运行（产物 `.so` 均满足 16 KB ELF 段对齐） |
| TTY 降级不做 | 宿主拒绝的 ioctl 原样返回错误 |
| 地址窗口 336 GiB | 不支持 48 TiB 处的 `MAP_FIXED`；窗口大小受宿主 VA 中最大连续空洞限制；实验性的 `io_uring` 与 `nftables` 保持关闭 |
| 安全模型 | 所有 Employee 共用应用 UID；native 代码被攻破后不保证 App 数据与其他容器的隔离，见[安全模型](security.md) |
| 网络 | `sandbox` / `bridge` 模式下远端 ICMP 错误不转发（traceroute 不可用），DNS 只答 A、AAAA 与 PTR；`host` 模式直通宿主内核网络栈但不可 checkpoint 且无特权端口，见[容器网络](../subsystems/kernel/network.md#限制)与[网络性能与开销](../results/network.md) |
| fork 成本 | 无空闲 executor 时要等 Android 创建进程；复用仍有映射与页管理成本。并发 fork 结果见[验收结果](../results/acceptance.md#arm64-baseline) |
| 文件元数据操作 | 容器 rootfs/overlay 启用 `Exclusive` 内存缓存（按 `state.attrEpoch` O(1) 校验），常规 `create(0:0)`/`unlink`/`rename(nlink=1)` 零 `flock`；但 `Shared` bind 挂载仍需逐级重验宿主路径，超出工作集的冷遍历及非默认 owner/硬链接操作仍有桶锁与元数据合成成本，见[宿主文件系统性能](../results/filesystem.md) |
| x86_64 | 能力边界取决于 Box64 兼容层与 shim x64 前端，见 [x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)与 [shim 能力边界](../subsystems/execution/overview.md#能力边界) |
| 图形与桌面 | 宿主硬件 Vulkan 探测要求 Vulkan ≥ 1.1（仅 Vulkan 1.0 或无硬件 Vulkan 的设备自动回落 GLES 3.2 + MobileGlues GL 4.0，均已支持 `Xwayland` glamor 硬件加速）；客体桌面直接独占虚拟 DRM/KMS（`/dev/dri/card0`）运行，GLES 与 Vulkan 统一经 `virtio-gpu-asg` 共享环传输，见[图形与桌面渲染实测](../results/graphics-and-desktop.md) |
