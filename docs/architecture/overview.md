# 总体架构

[文档目录](../README.md) · [模块职责](modules.md) · [应用界面与启动](app-ui.md) · [存储布局](storage-layout.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**Rosetta 在普通 Android 应用进程中运行 Linux 容器——覆盖完整容器引擎、独占虚拟 DRM/KMS 桌面与 2D/3D/Vulkan 图形、独立硬件视频编解码、摄像头采集、全双工音频、虚拟蓝牙与虚拟 TPM 2.0，无需宿主 root、硬件虚拟化或系统修改。** gVisor 的 Sentry 提供 Linux 内核语义；Rust 执行端 `shim` 将 guest 指令翻译为 A64 机器码在 Android AMS 管理的普通进程内运行；`x86_64` 程序经 `xta64`（Box64 装载、动态链接与库包装）装载后，全部 x64 指令同样由 `shim` 直接翻译执行。

`guest` 是容器内运行的 Linux 程序，`host` 是承载它的 Android 系统。`Sentry` 是 gVisor 的用户态内核，负责系统调用、进程、内存与文件系统；`executor` 是执行 guest 指令的 Employee 进程，内部由 `shim` 完成动态二进制翻译（DBT）。

---

## 进程与角色分层

所有业务能力由 `:boss` 进程中的 `BossService` 按统一进程树调度。每个 Employee 是普通应用 UID 的独立 Android Service 进程，固定承载 10 类 SPI 注册角色之一：

```mermaid
flowchart TB
    CLI["宿主机 devtools runsc / display"] -->|"content read /attach + h2c gRPC"| Edge["DevToolsProvider<br/>（:boss 进程）"]
    Docker["宿主机 docker CLI"] -->|"devtools docker 隧道"| Eng["engine（常驻）<br/>dockerd + containerd"]
    UI["App 界面<br/>MainActivity · Compose"] --> Boss["BossService（:boss 唯一 FGS）<br/>Employee 进程树 · 动态 FGS 租约"]
    Edge -->|"Boss"| Boss
    Boss -.->|"Persistent 常驻"| Eng
    Boss -.->|"SharedSingleton 按需单例"| Single["audio · bluetooth · codec · camera · inference<br/>按需拉起 · 空闲可回收"]
    Edge -->|"SentryControl（顶层）"| S["sentry（按容器）<br/>gVisor 内核 + 同进程 decorfs"]
    Eng -->|"SentryControl（子进程）"| S
    S -->|"EmployeeHost.spawn"| E["executor（按地址空间）<br/>shim（A64 / x64 DBT）"]
    S -.->|"可选具名子进程"| Child["display:&lt;id&gt; · tpm:&lt;id&gt;<br/>虚拟显示与 vTPM 2.0"]
    S <-->|"platform/asl 共享协议区"| E
    UI -.->|"DisplayControl（runtime/display/{kotlin,rust}/client）"| Child
```

### 控制面与 10 类角色分工

| 分类 | 角色 / 组件 | 物理分包归属 | 启动策略与父子关系 | 核心职责 |
|---|---|---|---|---|
| **控制面（`:boss`）** | `BossService` | `base` | 唯一 FGS（`:boss`） | 通用 Employee 进程树、父死子停级联回收、组件压力与插件化动态 FGS 租约；不认识容器、业务资产或通用服务发现 |
| **控制面（`:boss`）** | `AssetFileProvider` | `base` | 驻留 `:boss`（复用 FGS 生命周期防冻结） | 经 `ProxyAssetFds`（AppFuse `Os.pread` 优先 + 跨进程安全缓存副本回退）按逻辑名直接代理 APK 内无压缩 `ZIP_STORED` EROFS 资产（`core.erofs`、`fonts.erofs` 与 `features/*.erofs`）并缓存单 FD 只读分发，支持 `splitSourceDirs` 刷新，与 `framework/process` 解耦 |
| **调试入口（可选）** | `DevToolsProvider` | `split_devtools` | 驻留 `:boss`（复用 FGS 生命周期防冻结） | 宿主 CLI Fat APE（`assets/host/devtools`）下载、`/help` 与 `/attach` 认证 `DevToolsEdge` gRPC 会话入口，经公开 `Boss` Binder RPC 协作 |
| **容器引擎** | `engine` | `base` | `Persistent`（顶层常驻，`retainSelf=true`） | 运行 `dockerd` + embedded `containerd` 与扁平 L2 网桥；为每个容器 task 派生 `sentry` 子进程，见[容器引擎](../subsystems/engine/overview.md) |
| **核心执行** | `sentry` | `base` | `OnDemand`（`engine` 子进程或顶层，`retainSelf=true`） | 单容器（或共享网络沙箱）的 gVisor Kernel + 同进程 `decorfs`；经 `ContainerDriverRegistry` SPI 按需编排 7 类可选扩展 |
| **核心执行** | `executor` | `base` | `OnDemand`（`sentry` 子进程，`retainSelf=false`） | 承载一个 guest 地址空间的 `platform/asl` 执行端 `shim`；空闲按[池化策略](../subsystems/process/lifecycle.md#空闲-executor-复用池)留在所属 sentry 复用 |
| **显示与媒体（可选）** | `display` | `split_display` | `OnDemand`（`sentry` 具名子进程 `display:<id>`，`retainSelf=true`） | 独占虚拟 DRM/KMS、`evdev` 输入、`AgentBridge`、多线程 Kumquat GPU、`ImportedAhbStore`、Tier 1/2 呈现与前台显示界面/客户端，见[显示架构](../subsystems/display/architecture.md) |
| **显示与媒体（可选）** | `audio` | `split_audio` | `SharedSingleton`（零活跃可回收，`retainSelf=true`） | 全局嵌入式 PulseAudio 17.0 + Oboe 回放（`asl_output`）与麦克风采集（`asl_input`），见[音频系统](../subsystems/media/audio.md) |
| **显示与媒体（可选）** | `codec` | `split_codec` | `SharedSingleton`（60 s 空闲退出，`retainSelf=true`） | 独立硬件视频编解码：Java `MediaCodec` 硬解（`/dev/video32`）+ Rust NDK `AMediaCodec` 硬编（`/dev/video33`），见[硬件视频编解码](../subsystems/media/codec.md) |
| **显示与媒体（可选）** | `camera` | `split_camera` | `SharedSingleton`（60 s 空闲退出，`retainSelf=true`） | CameraX 1.7.0 虚拟摄像头 `/dev/video0..N`（CPU `memfd` + 硬件 AHB 零拷贝与多路扇出），见[摄像头子系统](../subsystems/media/camera.md) |
| **硬件外设（可选）** | `bluetooth` | `split_bluetooth` | `SharedSingleton`（60 s 空闲退出，`retainSelf=true`） | 基于公开 Android SDK + BlueZ 5.88 LGPL 与 `libasl.bluetooth.so` 的多容器蓝牙桥接（P2P D-Bus + `SCM_RIGHTS` `SOCK_SEQPACKET` + UniFFI `BluetoothHost`），见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| **硬件外设（可选）** | `tpm` | `split_tpm` | `OnDemand`（`sentry` 具名子进程 `tpm:<id>`，`retainSelf=true`） | 每容器独立软件 TPM 2.0（`libtpms` + AndroidKeyStore 静态加密与热快照），见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| **加速推理（可选）** | `inference` | `split_inference`（可选叠装 `split_inference_qnn`、`split_inference_neuropilot`） | `SharedSingleton`（零绑定可回收，`retainSelf=true`） | KServe v2 / Triton gRPC 宿主加速推理（ONNX Runtime 1.32.0 + 独立厂商 NPU SPI + 通用 `dev.asl.Shm1` 零拷贝 `/dev/shm`），见[宿主加速推理](../subsystems/inference/overview.md) |

上述 10 个可选动态分包（`display`、`audio`、`codec`、`camera`、`bluetooth`、`tpm`、`inference`、`inference_qnn`、`inference_neuropilot`、`devtools`）在 11 模块 `.aab` 与按需 Split APK 分发时独立下发（其中含专有厂商运行库的 `split_inference_qnn` 与 `split_inference_neuropilot` 适用 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)，当前仍设 `include_in_monolithic = False` 仅随动态分包下发以控制单体 APK 体积）；未安装对应 Split APK 时，请求其 `dev.asl.*` 标签或显示打开入口会明确抛出 `FeatureNotInstalledException`（`UnsupportedOperationException` 子类），未安装 `split_devtools` 时 `base.apk` 不含 `DevToolsProvider` 与 `assets/host/devtools`（宿主机已有二进制时 `devtools docker` 仍可直连 `EngineRole`），基础容器与仪表盘零受影响。

其中 `engine`、`sentry` 与 `executor` 的宿主 Linux 显示名分别设为 `dockerd`、`runsc-sandbox` 与 guest leader `comm`（空闲回池切为 `swapper`），其余外挂角色保持原 AMS 组件名；所有角色的 AMS 组件名与 Boss 身份保持不变，见[Linux 进程显示名](../subsystems/process/architecture.md#linux-进程显示名)。新角色实现 `Role` 与标注 `@AutoService(RoleFactory::class)` 的 Factory 即可自动发现接入，见[角色、进程树与管理链](../subsystems/process/architecture.md)。

---

## 指令怎样执行

| 输入 | 执行路径 |
|---|---|
| `arm64` Linux 程序 | Sentry 装载 ELF → `shim` A64 前端 → A64 机器码 |
| `x86_64` Linux 程序 | Sentry 识别 ELF → `xta64` 装载与库兼容 → `shim` x64 前端 → A64 机器码 |
| x64 调用已包装的系统库 | `xta64` 转换调用约定（或经 `ExecutionBridgeCache` 原生直调）→ A64 库 → `shim` A64 前端 |

ELF 是 Linux 可执行文件格式。`shim` 组成见[执行引擎概览](../subsystems/execution/overview.md)，x64 装载与 `/dev/shim` 见 [x86_64 兼容层](../subsystems/execution/x64-compat.md)。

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

guest 的系统调用、需要内核处理的缺页与信号由 Sentry 处理。`shim` 内部用于代码写保护和暂停的通知先在执行端处理；非直通白名单内的 x64 系统调用经 `xta64` 完成调用约定转换。地址、TPIDR 与 syscall 虚拟化见[代码生成](../subsystems/execution/codegen.md)，与 Sentry 的交接见 [Hosted 执行](../subsystems/execution/hosted.md)。

---

## 跨语言边界

| 边界 | 机制 | 契约 |
|---|---|---|
| 宿主机 CLI ↔ Android | `devtools runsc`/`display` 经 `content read /attach` 触发 `DevToolsProvider` 单条 h2c gRPC 流；`devtools docker` 经 `adb forward` HTTP/2 CONNECT 直连 `engine` | [DevTools CLI 概览](../subsystems/devtools/overview.md) · [容器引擎](../subsystems/engine/overview.md#docker-api) |
| 进程之间（Kotlin Binder RPC） | `framework/binder` `@BinderService` 声明 + KSP2 生成；`suspend fun` 走进程级单例 `BinderReplyRouter` 多路复用回包（O(1) `BinderProxy`）与双向取消；无 Broker 同 UID 端点发现由 `framework/binder/discovery`（`BinderDiscovery`）经动态广播与同步快照回传承载；大块数据走 `SharedReadableChannel`/`SharedWritableChannel` | [Binder RPC 与共享字节通道](../subsystems/ipc/binder.md) |
| Kotlin ↔ Go | 双 Action `gobind`（`tools/gobind/{go,kotlin}` + Protobuf IR + JNA Direct Mapping + KotlinPoet 2.5.0）与全 APK 唯一 `framework/gobind` 纯 Kotlin 运行时（`GoRuntime` 懒加载并委托 `AppGlobals.cleaner` 回收）；原生 `context.Context` ↔ `suspend` 双向协程与 `//gobind:record` 值类型；`engine`（`libasl.engine.so`）与 `sentry`（`libasl.core.sentry.so`）独立构建加载；跨语言集合结构用同源 Protobuf 批量传递 | [原生绑定边界](../subsystems/ipc/native-bindings.md#kotlin--gogobind--jna) |
| Kotlin ↔ Rust | `UniFFI 0.33` 统一驱动全部 **10 个**宿主 Rust 库：5 个零 Tokio/独立 Tokio 同步导出（`foundation/rust/jni`、`core/rust`、`display/rust/client`、`tpm/rust`、`inference/rust`）与 5 个 Tokio 异步导出（`audio`、`bluetooth`、`camera`、`codec`、`display/rust/server`） | [原生绑定边界](../subsystems/ipc/native-bindings.md#kotlin--rustuniffi-033-与-aidl-ndk-binder) |
| sentry ↔ executor | 引导（含移交 `/proc/self/{fd,limits}` 只读 FD 采样压力）、线程创建、映射 FD 交付、进程名与优先级正向降权统一走 `contracts/aidl/executor` 的单向 `IExecutor` NDK Binder（Go/cgo ↔ Rust/cxx）；共享现场、无锁票号队列与双页映射通道走 `contracts/abi/go/hosted` 协议区；中断与终止走内核信号 pipe | [Executor 通道与映射文件](../subsystems/ipc/executor-channel.md) |

Protobuf schema 只在顶层 `contracts/proto/` 定义一次（ASL 运行期协议在 `contracts/proto/asl/`，通用 `gobind` IR 在 `contracts/proto/gobind/ir.proto`），Go、JVM、Python（`devtools/python/cli`）、Rust 均由 Bazel 在输出树同源生成，见 [Protobuf 与二进制 ABI 契约](../subsystems/ipc/native-bindings.md#protobuf-与二进制-abi-契约)。

---

## 设计原则

| 边界 | 当前做法 |
|---|---|
| App 与框架 | App 提供界面、默认选择和业务流程；`framework/` 与 `runtime/` 提供通用运行机制，依赖方向单向由 App 指向框架，见[模块职责](modules.md) |
| 命名边界 | `ASL`（组织与内部子系统/框架/契约/guest 表面）与 `Rosetta`（对外旗舰 App 产品名与内置控制台）严格分离，见下文[内部与对外命名边界](#内部与对外命名边界) |
| 构建基础设施 | `bazel/` 工具链与规则、CI 与构建辅助脚本采用项目无关的通用命名（如 `@ndk_tools`、`@android_sdk_tools`、`buildtools.*`），不硬编码 `rosetta` 或 `asl`；产物与业务专有名由调用方显式传参 |
| Android 与进程 | Android 管理所有 Employee Service；Boss 负责创建、绑定、级联回收与插件化动态 FGS 租约；生产 Kotlin 代码统一收口至 `QueuedWork` 与 `Dispatchers.IO`（Detekt `ForbiddenImport` 门禁） |
| gVisor 与执行端 | Sentry 通过自研原生 `platform/asl` 与 `shim` 协作，协议单源定义于 `contracts/abi/go/hosted`，见 [asl 执行平台](../subsystems/kernel/asl-platform.md) |
| 文件与资源 | rootfs 由调用方提供；运行时资源由统一 `Resources` 抽象（`OpenImageFD(name)`）拆分为无压缩 16 KiB EROFS 镜像（APK/Split 内以 `ZIP_STORED` 直存 `core.erofs`、`fonts.erofs` 与 `features/{display,codec,audio,inference}.erofs`，由 `AssetFileProvider` 经 `ProxyAssetFds` 交付偏移 0 共享 FD），在 `/mnt/asl/` `0555` `tmpfs` 骨架上经上游 `fsimpl/erofs` 按能力只读懒挂载，配合只读 `fsimpl/hostfonts` 共享 Android 系统与宿主字体后封口，见[运行期资产与 rootfs](../subsystems/kernel/assets-and-rootfs.md) |
| 安全与隐私 | 所有 Employee 共用应用 UID，仅对执行线程安装轻量 seccomp；摄像头、麦克风与蓝牙按权限/FGS 租约门禁管理，静态密钥经 AndroidKeyStore 保护，见[安全模型](security.md) |
| 升级 | 卸载重装、从空数据部署，不提供跨版本数据迁移与向后兼容层 |

### 内部与对外命名边界

| 维度 | 内部统一 `asl` / `ASL` | 对外旗舰 App 保留 `Rosetta` / `rosetta` |
|---|---|---|
| Kotlin 包与应用标识 | `com.github.asl.*`（`framework/`、`runtime/`、`devtools/`） | `com.github.asl.rosetta`（App 包名、`applicationId`、Provider authority） |
| 宿主原生库与 Rust crate | 点分 `.so`：`libasl.{foundation.jni,core.sentry,core.shim,engine,audio,bluetooth,camera,codec,display,display.client,tpm}.so`；Cargo 包 `asl-*` / crate `asl_*`（执行端保留 `shim`） | 分发产物：`rosetta-{debug,release}.{apk,aab}`、`rosetta-{debug,release}-{base,split-*}.apk` |
| Guest 表面与系统符号 | `/mnt/asl/`、`ASL_*`、`libasl.graphics.{egl,gbm,vulkan}.so`、`libasl.codec.vaapi.so`（`asl_drv_video.so` 为指向它的 `libva` 兼容符号链接）、`asl-guest-agent`、`asl-oboe`、`asl_output`、`asl_input`、`asl_gfxstream_*`、`asl_adrenotools_*`、`asl-{pa,sink,source,vsync,kumquat,kq-*,ahb-*,cam-gl-*,enc-gl-*,bt-reactor}`、`asl_syncobj`、`AslLayer-*` | —（不向客体暴露 `rosetta`） |
| 契约、标签与 CLI | Protobuf `contracts/proto/asl/`（`asl.{hosted,dashboard,devtools}`）与 `contracts/proto/grpcjsb/`、OCI 标签 `dev.asl.*`、gRPC 头 `x-asl-token`、CLI 套接字 `~/.asl/docker.sock` / `\\.\pipe\asl-docker` 与 Docker context `asl` | 内置控制台容器 `rosetta-ui` / `rosetta/ui`、`--rosetta-*` |
| 用户可见界面与 Git 坐标 | —（不向普通 App 用户暴露 `asl`） | App 名称/图标/Compose 与 Arcane WebUI 文案；仓库名、`go.mod` 模块路径、fork 分支名 `rosetta` |

---

## 已知限制

| 限制 | 影响 |
|---|---|
| 只支持 4 KiB 页设备 | 16 KiB 页内核的设备不能运行（产物 `.so` 均满足 16 KB ELF 段对齐） |
| TTY 降级不做 | 宿主拒绝的 ioctl 原样返回错误 |
| 地址窗口 336 GiB | 不支持 48 TiB 处的 `MAP_FIXED`；窗口大小受宿主 VA 中最大连续空洞限制；实验性的 `io_uring` 与 `nftables` 保持关闭 |
| 安全模型 | 所有 Employee 共用应用 UID；native 代码被攻破后不保证 App 数据与其他容器的隔离，见[安全模型](security.md) |
| 网络 | `sandbox` / `bridge` 模式下远端 ICMP 错误不转发（traceroute 不可用），DNS 只答 A、AAAA 与 PTR；`host` 模式直通宿主内核网络栈但不可 checkpoint 且无特权端口，见[容器网络](../subsystems/kernel/network.md#限制)与[网络性能](../results/network.md) |
| Checkpoint 范围 | 开启 `display`、`codec`、`camera`、`bluetooth`、`inference`、`fonts` 或 `--network host` 的容器与多容器沙箱不支持 checkpoint；`tpm` 容器支持热快照（绑定当前设备 KeyStore），见 [Checkpoint 与 Restore](../subsystems/kernel/checkpoint.md#契约与限制) |
| fork 成本 | 无空闲 executor 时要等 Android 创建进程；复用仍有映射与页管理成本。并发 fork 结果见[验收结果](../results/acceptance.md#arm64-baseline) |
| 文件元数据操作 | 容器 rootfs/overlay 启用 `Exclusive` 内存缓存（按 `state.attrEpoch` O(1) 校验），常规 `create(0:0)`/`unlink`/`rename(nlink=1)` 零 `flock`；但 `Shared` bind 挂载仍需逐级重验宿主路径，超出工作集的冷遍历及非默认 owner/硬链接操作仍有桶锁与元数据合成成本，见[文件系统性能](../results/filesystem.md) |
| x86_64 | 能力边界取决于 Box64 兼容层与 `shim` x64 前端，见 [x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)与 [shim 能力边界](../subsystems/execution/overview.md#能力边界) |
| 图形与硬件外设 | 宿主硬件 Vulkan 探测要求 Vulkan ≥ 1.1（仅 Vulkan 1.0 或无硬件 Vulkan 自动回落 GLES 3.2 + MobileGlues GL 4.0）；蓝牙基于公开 SDK，不开放原始 HCI 与 A2DP/HFP；摄像头与麦克风依赖运行时权限及 Android 后台 FGS 策略 |
