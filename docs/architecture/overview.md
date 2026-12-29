# 总体架构

[文档目录](../README.md) · [模块职责](modules.md) · [应用界面与启动](app-ui.md) · [存储布局](storage-layout.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**Rosetta 在普通 Android 应用进程中运行 `arm64`、`x86` 与 `x86_64` Linux 容器以及原生 ARM64 Wine ARM64EC/WoW64 载荷，无需宿主 root、硬件虚拟化或系统修改。** 系统由用户态 Linux 内核（gVisor `Sentry`）、单层 Rust 动态二进制翻译器（`shim`）与嵌入式 Docker Engine 组成，并在 4 KiB 与 16 KiB 宿主页内核上统一提供 4 KiB 客体虚拟页语义（见[子页虚拟化](../subsystems/execution/subpage-virtualization.md)）。

- **内核与执行**：`Sentry` 负责 Linux 系统调用、进程、内存与文件系统；`shim` 在 Android AMS 托管的 `executor` Service 进程中将客体指令翻译为 A64 机器码。
- **跨架构与外设**：Linux `x86`/`x86_64` 经 `guest/xta64/linux/`（Box64/Box32）、Windows PE 经 `guest/xta64/wine/` 接入 `/dev/xta64`，全部指令由 `shim` 单层执行；图形、音视频、摄像头、蓝牙、USB、vTPM 与加速推理按需以动态分包挂载。

---

## 进程与角色分层

`:supervisor` 进程中的 `SupervisorService` 编排统一进程树。每个 Employee 是普通应用 UID 的独立 Android Service 进程，固定承载 **10 类** SPI 注册角色之一：

```mermaid
flowchart TB
    CLI["宿主机 devtools runsc / display"] -->|"content read /attach + h2c gRPC"| Edge["DevToolsProvider · :supervisor"]
    Docker["宿主机 docker CLI"] -->|"devtools docker 隧道"| Eng["engine · Persistent（dockerd + containerd）"]
    UI["App 界面 · MainShellActivity / MainFragment · Compose"] --> Sup["SupervisorService · :supervisor 唯一 FGS"]
    Edge -->|"Supervisor RPC"| Sup
    Sup -.-> Eng
    Sup -.->|"SharedSingleton 按需单例"| Single["audio · codec · camera · bluetooth · inference"]
    Edge & Eng -->|"SentryControl"| S["sentry · 每容器（gVisor + decorfs + USB）"]
    S -->|"EmployeeHost.spawn"| E["executor · 按地址空间（shim DBT）"]
    S -.->|"可选具名子进程"| Child["graphics · tpm（按容器隔离）"]
    S <-->|"platform/asl 共享协议区"| E
    UI -.->|"GraphicsControl"| Child
```

### 控制面与 10 类角色分工

| 分类 | 角色 / 组件 | 分包归属 | 启动策略与父子关系 | 核心职责 |
|---|---|---|---|---|
| **控制面** | `SupervisorService` | `base` | 唯一 FGS（`:supervisor`） | Employee 进程树、父死子停级联回收与动态 FGS 租约；不感知容器业务 |
| **调试入口** | `DevToolsProvider` | `split_devtools` | 驻留 `:supervisor` | 宿主 Fat APE 下载、`/help` 与 `/attach` 认证 gRPC 入口 |
| **容器引擎** | `engine` | `base` | `Persistent`（顶层常驻） | `dockerd` + embedded `containerd` + BuildKit 与扁平 L2 网桥，见[容器引擎](../subsystems/engine/overview.md) |
| **核心执行** | `sentry` | `base` | `OnDemand`（`engine` 子进程或顶层） | 每容器 gVisor 内核、同进程 `decorfs`、EROFS 交付、内置 `UsbManager` 原始设备直通（[USB 直通](../subsystems/devices/usb.md)）与 `ContainerDriver` SPI 编排 |
| **核心执行** | `executor` | `base` | `OnDemand`（`sentry` 子进程） | 单地址空间 `platform/asl` 执行端 `shim`，空闲按[复用池](../subsystems/process/lifecycle.md#空闲-executor-复用池)回收 |
| **图形显示** | `graphics` | `split_graphics` | `OnDemand`（`sentry` 具名子进程） | 虚拟 DRM/KMS、`evdev`、多线程 Kumquat GPU、Tier 1/2 呈现与前台显示客户端，见[图形架构](../subsystems/graphics/architecture.md) |
| **音视频与摄像头** | `audio` | `split_audio` | `SharedSingleton`（零活跃回收） | 嵌入式 PulseAudio + Oboe 回放与麦克风采集，见[音频系统](../subsystems/media/audio.md) |
| **音视频与摄像头** | `codec` | `split_codec` | `SharedSingleton`（60 s 空闲退出） | 硬件视频解码（`/dev/video32`，`MediaCodec`）与编码（`/dev/video33`，`AMediaCodec`），见[硬件编解码](../subsystems/media/codec.md) |
| **音视频与摄像头** | `camera` | `split_camera` | `SharedSingleton`（60 s 空闲退出） | CameraX 虚拟摄像头 `/dev/video0..N`，支持 CPU/AHB 零拷贝扇出，见[摄像头](../subsystems/media/camera.md) |
| **硬件外设** | `bluetooth` | `split_bluetooth` | `SharedSingleton`（60 s 空闲退出） | 公开 Android SDK + BlueZ LGPL 多容器蓝牙虚拟化，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| **硬件外设** | `tpm` | `split_tpm` | `OnDemand`（`sentry` 具名子进程） | 每容器独立软件 TPM 2.0（`libtpms` + AndroidKeyStore 静态加密与热快照），见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| **加速推理** | `inference` | `split_inference` + 厂商分包 | `SharedSingleton`（零绑定回收） | KServe v2 gRPC 宿主加速推理（ORT + 厂商 NPU SPI + `dev.asl.Shm1` 零拷贝 `/dev/shm`），见[宿主加速推理](../subsystems/inference/overview.md) |

### 动态分包与缺装语义

- **14 模块按需分发**：`base` + 13 个可选 Split（`graphics`、3 个独立 Vulkan 驱动分包 `graphics_{turnip,panvk,radv}`、`audio`、`codec`、`camera`、`bluetooth`、`tpm`、`inference`、`inference_qnn`、`inference_neuropilot`、`devtools`）。3 个独立 Vulkan 驱动分包与含专有厂商运行库的 `split_inference_{qnn,neuropilot}`（适用 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)）仅随 Split/AAB 按需下发，不进入单体 APK。
- **缺装快速失败**：请求未安装 Split 的 `dev.asl.*` 能力或显示入口时直接抛出 `FeatureNotInstalledException`；未装 `split_devtools` 时基础容器与仪表盘不受影响。
- **进程命名与 SPI 扩展**：`engine`/`sentry`/`executor` 的宿主 Linux 显示名分别设为 `dockerd`、`runsc-sandbox` 与 guest leader `comm`（回池切为 `swapper`）。SPI 与启动策略细节见[服务、进程树与管理链](../subsystems/process/architecture.md)。

---

## 指令怎样执行

| 输入 | 执行路径 |
|---|---|
| `arm64` Linux ELF | Sentry 装载 ELF → `shim` A64 前端 → A64 机器码 |
| `x86` / `x86_64` Linux ELF | Sentry 经 `xta64-{x86,x64}` 识别 → Box64/Box32 装载与库包装 → `shim` x86/x64 前端 → A64 机器码 |
| x86/x64 调用已包装系统库 | `xta64` 转换调用约定（简单库经 `ExecutionBridgeCache` 直调）→ A64 库 → `shim` A64 前端 |
| Windows PE（原生 ARM64 Wine 10/11） | 容器内 Wine 加载 `/mnt/asl/opt/xta64/wine/asl.xtajit{64,}.dll` → `/dev/xta64` 零拷贝互调 → `shim` x86/x64 前端，见[Wine 仿真器](../subsystems/execution/wine-compat.md) |

```mermaid
sequenceDiagram
    participant C as 宿主机 devtools runsc
    participant P as DevToolsProvider · supervisor
    participant Sup as Supervisor
    participant S as sentry
    participant E as executor
    C->>P: content read /attach
    P->>C: Attach（h2c gRPC，按需启动 Supervisor）
    C->>P: Start 与 stdin 流
    P->>Sup: spawn sentry
    P->>S: SentryControl.initialize / start
    S->>Sup: EmployeeHost.spawn executor
    Sup->>E: 创建并连接 Employee
    S->>E: 共享协议区与映射
    E->>E: 翻译并执行 guest 代码
    E->>S: syscall / 缺页 / 信号
    S-->>E: 结果，继续执行
    P-->>C: stdout / stderr / Exit
```

guest 系统调用、缺页与信号交由 Sentry 处理；代码写保护、暂停与 16 KiB 子页故障由 `shim` 与 Sentry 协同处理，详见[执行引擎概览](../subsystems/execution/overview.md)、[Hosted 执行](../subsystems/execution/hosted.md)与[子页虚拟化](../subsystems/execution/subpage-virtualization.md)。

---

## 跨语言边界

全仓跨语言契约单源定义于 `contracts/`（Protobuf、AIDL、Parcel、P2P D-Bus 与二进制 ABI），机制与完整库清单单一维护于[跨语言原生绑定](../subsystems/ipc/native-bindings.md)：

| 边界 | 机制 | 权威文档 |
|---|---|---|
| 宿主机 CLI ↔ Android | `devtools runsc`/`display` 走 `/attach` 单条 h2c gRPC 流；`devtools docker` 走 `adb forward` HTTP/2 CONNECT | [DevTools 总览](../subsystems/devtools/overview.md) · [容器引擎](../subsystems/engine/overview.md#docker-api) |
| Kotlin ↔ Kotlin（跨进程） | `@BinderService` 协程 Binder RPC（KSP2 生成）、`BinderDiscovery` 无 Broker 发现与共享内存字节通道 | [Binder RPC](../subsystems/ipc/binder.md) |
| Kotlin ↔ Go | 双 Action `gobind`（Protobuf IR + JNA + KotlinPoet）支撑 `libasl.{engine,sentry,webui}.so` | [Kotlin ↔ Go](../subsystems/ipc/native-bindings.md) |
| Kotlin ↔ Rust | `UniFFI` 覆盖全部宿主 Rust 原生库（零手写 JNI） | [Kotlin ↔ Rust](../subsystems/ipc/native-bindings.md) |
| sentry ↔ executor | 控制面走单向 `IExecutor` NDK Binder，数据面走 `platform/asl` 共享协议区，中断走内核信号 pipe | [Executor 通道](../subsystems/ipc/executor-channel.md) |
| sentry ↔ 硬件扩展 | 无 Broker P2P D-Bus（`zbus` ↔ `godbus`，支持 `SCM_RIGHTS` FD 传递） | [跨语言原生绑定](../subsystems/ipc/native-bindings.md) |

---

## 设计原则

| 边界 | 现行做法 |
|---|---|
| App 与框架 | App 承载界面与业务流程，`framework/` 与 `runtime/` 提供通用机制，依赖单向由 App 指向框架，见[模块职责](modules.md) |
| 命名边界 | `ASL`（组织、内部框架/子系统/契约与 guest 表面）与 `Rosetta`（对外旗舰 App 与内置控制台）严格划界，见下文 |
| 构建基础设施 | `bazel/` 工具链、规则、CI 与脚本采用项目无关的通用命名；产物与业务名由具体目标显式传入 |
| Android 与进程 | AMS 托管全部 Employee Service，Supervisor 管生命周期与 FGS 租约；生产 Kotlin 调度收口至 `QueuedWork` 与 `Dispatchers.IO` |
| gVisor 与执行端 | Sentry 经树外原生 `platform/asl` 与 `shim` 协作，线协议单源定义于 `contracts/abi/go/hosted`，见[asl 执行平台](../subsystems/kernel/asl-platform.md) |
| 文件与资源 | rootfs 由调用方提供并经 `decorfs` 承载；只读载荷以 16 KiB 无压缩 EROFS 懒挂 `/mnt/asl/`，见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| 安全与升级 | 同 UID 模型下仅执行线程装轻量 seccomp，静态密钥由 AndroidKeyStore 加密（[安全模型](security.md)）；升级采用卸载重装、从空数据开始，不留向后兼容层 |

### 内部与对外命名边界

| 维度 | 内部统一 `asl` / `ASL` | 对外旗舰 App 保留 `Rosetta` / `rosetta` |
|---|---|---|
| Kotlin 包与应用标识 | `com.github.asl.*`（`framework/`、`runtime/`、`devtools/`） | `com.github.asl.rosetta`（App 包名、`applicationId`、Provider authority） |
| 宿主原生库与 Rust crate | 点分 `.so`：`libasl.<domain>[.<part>].so`（13 个自研宿主库）；Cargo 包 `asl-*` / crate `asl_*`（执行端保留 `shim`） | 分发产物：`rosetta-{debug,release}.{apk,aab}`、`rosetta-{debug,release}-{base,split-*}.apk` |
| Guest 表面与系统符号 | `/mnt/asl/`、`ASL_*`、`libasl.graphics.{egl,gbm,vulkan}.so`、`libasl.codec.vaapi.so`（`asl_drv_video.so` 符号链接）、`asl-*`/`AslLayer-*` | —（不向客体暴露 `rosetta`） |
| 契约、标签与 CLI | `contracts/proto/{asl,gobind,grpcjsb}/`、OCI 标签 `dev.asl.*`、`x-asl-token`、CLI context `asl` | 宿主 WebUI 进程名 `rosetta-webui`、字体路由 `/__rosetta_fonts/`、主题样式 ID `webui-app-theme` |
| 用户可见界面与 Git 坐标 | —（不向普通用户暴露 `asl`） | App 名称/图标、Compose 与 WebUI 文案；仓库名、`go.mod` 路径、fork 分支名 `rosetta` |

---

## 已知限制

| 限制 | 影响 |
|---|---|
| 宿主页大小 | 支持 4 KiB 与 16 KiB 宿主页内核（详见[子页虚拟化](../subsystems/execution/subpage-virtualization.md)），暂不支持 64 KiB 宿主页 |
| 不做 TTY 降级 | 宿主拒绝的终端 ioctl 原样返回错误 |
| 地址窗口与内核特性 | 客体虚拟地址窗口上限 **312 GiB**（预留 320 GiB 含上下各 4 GiB 守卫），不支持 48 TiB `MAP_FIXED`；`io_uring` 与 `nftables` 关闭 |
| 安全模型 | 全部 Employee 共用应用 UID；native 代码被攻破后不提供跨容器或 App 数据隔离，见[安全模型](security.md) |
| 网络 | `sandbox`/`bridge` 不转发远端 ICMP 错误且无组播/mDNS 与原始套接字，端口发布默认绑 `127.0.0.1`；`host` 模式不可 checkpoint 且无 `<1024` 特权端口，见[容器网络](../subsystems/kernel/network.md#限制) |
| Checkpoint 范围 | 开启 `graphics`/`codec`/`camera`/`bluetooth`/`usb`/`inference`/`fonts`、`--network host` 或多容器沙箱均不支持 checkpoint；`tpm` 支持热快照且绑定本机 KeyStore，见[Checkpoint 限制](../subsystems/kernel/checkpoint.md#契约与限制) |
| fork 与冷元数据成本 | 无空闲 executor 时需等待 AMS 拉起新进程；`Exclusive` VFS 缓存加速 rootfs/overlay，但 `Shared` bind 挂载仍逐级重验，见[文件系统成本](../results/filesystem.md)与[验收结果](../results/acceptance.md#arm64-baseline) |
| x86 / x86_64 与 Wine | 覆盖范围取决于 Box64/Box32 库包装、Wine ARM64EC/WoW64 接口与 `shim` x86/x64 前端，见[x64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)与[执行引擎边界](../subsystems/execution/overview.md#能力边界) |
| 图形与硬件外设 | 硬件 Vulkan 需 ≥ 1.1（否则回落 GLES 3.2 + MobileGlues GL 4.0）；蓝牙基于公开 SDK 不开放原始 HCI 与 A2DP/HFP；USB 需逐设备弹窗授权且驱动解绑受 OEM SELinux 制约；摄像头与麦克风受权限和后台 FGS 策略约束 |
