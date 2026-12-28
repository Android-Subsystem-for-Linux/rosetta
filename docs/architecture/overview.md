# 总体架构

[文档目录](../README.md) · [模块职责](modules.md) · [应用界面与启动](app-ui.md) · [存储布局](storage-layout.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**Rosetta 在普通 Android 应用进程中运行 `arm64`、`x86` 与 `x86_64` Linux 容器以及原生 ARM64 Wine ARM64EC/WoW64 载荷，无需宿主 root、硬件虚拟化或系统修改。** 它提供完整容器引擎、虚拟 DRM/KMS 桌面与 2D/3D/Vulkan 图形、硬件视频编解码、摄像头采集、全双工音频、虚拟蓝牙、USB 原始设备直通、虚拟 TPM 2.0 与 KServe v2 加速推理。

- **内核与执行**：gVisor `Sentry` 提供 Linux 内核语义，负责系统调用、进程、内存与文件系统；Rust 执行端 `shim` 在 Android AMS 管理的 `executor` 进程中将 guest 指令翻译为 A64 机器码。
- **跨架构兼容**：Linux `x86` / `x86_64` ELF 经 `guest/xta64/linux/`（Box64/Box32 装载与库包装）接入 `/dev/xta64`。原生 ARM64 Wine 10/11 载荷经 `guest/xta64/wine/` 接入，全部指令统一由 `shim` 单层翻译执行。

---

## 进程与角色分层

所有业务能力由 `:supervisor` 进程中的 `SupervisorService` 按统一进程树调度。每个 Employee 是普通应用 UID 的独立 Android Service 进程，固定承载 **10 类** SPI 注册角色之一：

```mermaid
flowchart TB
    CLI["宿主机 devtools runsc / display"] -->|"content read /attach + h2c gRPC"| Edge["DevToolsProvider<br/>:supervisor 进程"]
    Docker["宿主机 docker CLI"] -->|"devtools docker 隧道"| Eng["engine · 常驻<br/>dockerd + containerd"]
    UI["App 界面<br/>MainActivity · Compose"] --> Sup["SupervisorService · :supervisor 唯一 FGS<br/>Employee 进程树 · 动态 FGS 租约"]
    Edge -->|"Supervisor"| Sup
    Sup -.->|"Persistent 常驻"| Eng
    Sup -.->|"SharedSingleton 按需单例"| Single["audio · bluetooth · codec · camera · inference<br/>按需拉起 · 空闲可回收"]
    Edge -->|"SentryControl · 顶层"| S["sentry · 按容器<br/>gVisor 内核 + 同进程 decorfs + 内置 USB"]
    Eng -->|"SentryControl · 子进程"| S
    S -->|"EmployeeHost.spawn"| E["executor · 按地址空间<br/>shim · A64 / x86 / x64 DBT"]
    S -.->|"可选具名子进程"| Child["graphics:&lt;id&gt; · tpm:&lt;id&gt;<br/>虚拟图形与 vTPM 2.0"]
    S <-->|"platform/asl 共享协议区"| E
    UI -.->|"GraphicsControl · 前台客户端"| Child
```

### 控制面与 10 类角色分工

| 分类 | 角色 / 组件 | 分包归属 | 启动策略与父子关系 | 核心职责 |
|---|---|---|---|---|
| **控制面** | `SupervisorService` | `base` | 唯一 FGS（`:supervisor`） | 通用 Employee 进程树、父死子停级联回收、压力治理与动态 FGS 租约；不感知容器业务 |
| **调试入口** | `DevToolsProvider` | `split_devtools` | 驻留 `:supervisor` | 宿主 Fat APE 下载、`/help` 与 `/attach` 认证 gRPC 会话入口，经公开 `Supervisor` RPC 协作 |
| **容器引擎** | `engine` | `base` | `Persistent`（顶层常驻） | 运行 `dockerd` + embedded `containerd` 与扁平 L2 网桥，为容器 task 派生 `sentry`，见[容器引擎](../subsystems/engine/overview.md) |
| **核心执行** | `sentry` | `base` | `OnDemand`（`engine` 子进程或顶层） | 单容器 gVisor 内核、同进程 `decorfs`、进程内 EROFS 交付、内置公开 `UsbManager` 原始设备直通（见[USB 直通](../subsystems/devices/usb.md)），并通过 `ContainerDriver` SPI 编排可选扩展 |
| **核心执行** | `executor` | `base` | `OnDemand`（`sentry` 子进程） | 承载单个 guest 地址空间的 `platform/asl` 执行端 `shim`，空闲按[池化策略](../subsystems/process/lifecycle.md#空闲-executor-复用池)复用 |
| **图形与媒体** | `graphics` | `split_graphics` | `OnDemand`（`sentry` 具名子进程） | 虚拟 DRM/KMS、`evdev`、多线程 Kumquat GPU、Tier 1/2 呈现与前台显示客户端，见[图形架构](../subsystems/graphics/architecture.md) |
| **显示与媒体** | `audio` | `split_audio` | `SharedSingleton`（零活跃可回收） | 全局嵌入式 PulseAudio 17.0 + Oboe 回放与麦克风采集，见[音频系统](../subsystems/media/audio.md) |
| **显示与媒体** | `codec` | `split_codec` | `SharedSingleton`（60 s 空闲退出） | 硬件视频编解码：Java `MediaCodec` 硬解（`/dev/video32`）与 Rust NDK `AMediaCodec` 硬编（`/dev/video33`），见[硬件编解码](../subsystems/media/codec.md) |
| **显示与媒体** | `camera` | `split_camera` | `SharedSingleton`（60 s 空闲退出） | CameraX 1.7.0 虚拟摄像头 `/dev/video0..N`，支持 CPU `memfd` 与硬件 AHB 零拷贝扇出，见[摄像头](../subsystems/media/camera.md) |
| **硬件外设** | `bluetooth` | `split_bluetooth` | `SharedSingleton`（60 s 空闲退出） | 基于公开 Android SDK 与 BlueZ 5.88 LGPL 的多容器蓝牙虚拟化，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| **硬件外设** | `tpm` | `split_tpm` | `OnDemand`（`sentry` 具名子进程） | 每容器独立软件 TPM 2.0（`libtpms` + AndroidKeyStore 静态加密与热快照），见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| **加速推理** | `inference` | `split_inference` + 厂商分包 | `SharedSingleton`（零绑定可回收） | KServe v2 gRPC 宿主加速推理（ONNX Runtime 1.32.0 + 厂商 NPU SPI + `dev.asl.Shm1` 零拷贝 `/dev/shm`），见[宿主加速推理](../subsystems/inference/overview.md) |

### 动态分包与缺装语义

- **11 模块按需分发**：除 `base` 外，提供 10 个可选 Split：`graphics`、`audio`、`codec`、`camera`、`bluetooth`、`tpm`、`inference`、`inference_qnn`、`inference_neuropilot`、`devtools`。含专有厂商运行库的 `split_inference_qnn` 与 `split_inference_neuropilot` 适用 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)，仅随动态分包下发而不并入单体 APK。
- **缺装快速失败**：未安装对应 Split 时，请求其 `dev.asl.*` 能力或打开显示入口会抛出 `FeatureNotInstalledException`。未装 `split_devtools` 时 `base.apk` 不含 `DevToolsProvider` 与 `assets/host/devtools`（已有宿主二进制仍可经 `devtools docker` 直连引擎），基础容器与仪表盘不受影响。
- **进程命名与 SPI 扩展**：`engine`、`sentry` 与 `executor` 的宿主 Linux 显示名分别设为 `dockerd`、`runsc-sandbox` 与 guest leader `comm`（空闲回池切为 `swapper`），AMS 组件名与 Supervisor 身份保持不变。新业务服务直接继承 `EmployeeService` 并以 `@AutoService(EmployeeFactory::class)` 注册即可接入，见[服务、进程树与管理链](../subsystems/process/architecture.md)。

---

## 指令怎样执行

| 输入 | 执行路径 |
|---|---|
| `arm64` Linux ELF | Sentry 装载 ELF → `shim` A64 前端 → A64 机器码 |
| `x86` / `x86_64` Linux ELF | Sentry 经 `xta64-x86` / `xta64-x64` 识别 → `xta64`（Box64/Box32）装载与库兼容 → `shim` x86/x64 前端 → A64 机器码 |
| x86/x64 调用已包装系统库 | `xta64` 转换调用约定（64 位简单库经 `ExecutionBridgeCache` 原生直调）→ A64 库 → `shim` A64 前端 |
| Windows PE（原生 ARM64 Wine 10/11：ARM64EC / WoW64） | 容器内 Wine 装载 `/mnt/asl/opt/xta64/wine/{asl.xtajit64.dll,asl.xtajit.dll}` → `/dev/xta64` 零拷贝互调 → `shim` x86/x64 前端，见[Wine 仿真器](../subsystems/execution/wine-compat.md) |

`shim` 组成见[执行引擎概览](../subsystems/execution/overview.md)，Linux x86/x64 装载与 `/dev/xta64` 见 [x86 / x86_64 兼容层](../subsystems/execution/x64-compat.md)。

```mermaid
sequenceDiagram
    participant C as 宿主机 devtools runsc
    participant P as DevToolsProvider (:supervisor)
    participant Sup as Supervisor
    participant S as sentry
    participant E as executor
    C->>P: content read /attach
    P->>C: Attach（h2c gRPC，按需 StartSupervisor）
    C->>P: Start 与 stdin 流
    P->>Sup: spawn(sentry, 容器 ID)
    P->>S: SentryControl.initialize / start
    S->>Sup: EmployeeHost.spawn(executor)
    Sup->>E: 创建并连接 Employee
    S->>E: 共享现场与队列
    E->>E: 翻译并执行
    E->>S: syscall / 缺页 / 信号
    S-->>E: 结果，继续执行
    P-->>C: stdout / stderr / Exit
```

guest 的系统调用、缺页与信号由 Sentry 处理；`shim` 内部代码写保护与暂停通知在执行端本地处理，非直通白名单内的 x86/x64 系统调用经 `xta64` 完成调用约定转换。详见[代码生成](../subsystems/execution/codegen.md)与 [Hosted 执行](../subsystems/execution/hosted.md)。

---

## 跨语言边界

| 边界 | 机制与职责边界 | 契约 |
|---|---|---|
| 宿主机 CLI ↔ Android | `devtools runsc`/`display` 经 `/attach` 建立单条 h2c gRPC 流；`devtools docker` 经 `adb forward` HTTP/2 CONNECT 直连 `engine` | [DevTools 总览](../subsystems/devtools/overview.md) · [容器引擎](../subsystems/engine/overview.md#docker-api) |
| 进程之间（Kotlin Binder RPC） | `@BinderService` + KSP2 生成强类型代理，`BinderReplyRouter` 多路复用 `suspend` 回包与双向取消；同 UID 动态发现走 `BinderDiscovery`，大块数据走共享内存字节通道 | [Binder RPC](../subsystems/ipc/binder.md) |
| Kotlin ↔ Go | 双 Action `gobind`（Protobuf IR + JNA + KotlinPoet）与唯一共享运行时，支持双向 `suspend` 协程与值类型；`libasl.engine.so`、`libasl.sentry.so` 与 `libasl.webui.so` 独立加载 | [Kotlin ↔ Go](../subsystems/ipc/native-bindings.md#kotlin--gogobind--jna) |
| Kotlin ↔ Rust | `UniFFI 0.33` 覆盖全部 10 个宿主 Rust 库：3 个零 Tokio 同步、2 个内置 Tokio 同步、5 个 Tokio 异步导出，均无手写 JNI | [Kotlin ↔ Rust](../subsystems/ipc/native-bindings.md#kotlin--rustuniffi-033-与-aidl-ndk-binder) |
| sentry ↔ executor | 控制面（引导、建线程、映射 FD、进程名/优先级）直走单向 `IExecutor` NDK Binder；数据面走 `platform/asl` 共享协议区；中断与终止走内核信号 pipe | [Executor 通道](../subsystems/ipc/executor-channel.md) |

所有跨语言 Protobuf schema 均在 `contracts/proto/` 单源定义，覆盖运行期 `asl/`、绑定中间表示 `gobind/ir.proto` 与 WebView 帧协议 `grpcjsb/frame.proto`。Bazel 按需向 Go、JVM、Python、Rust 与 TypeScript 同源生成，见[Protobuf 与二进制 ABI 契约](../subsystems/ipc/native-bindings.md#protobuf-与二进制-abi-契约)。

---

## 设计原则

| 边界 | 当前做法 |
|---|---|
| App 与框架 | App 承载界面与业务流程，`framework/` 与 `runtime/` 提供通用机制，依赖单向由 App 指向框架，见[模块职责](modules.md) |
| 命名边界 | `ASL`（组织、内部框架/子系统/契约与 guest 表面）与 `Rosetta`（对外旗舰 App 产品名与内置控制台）严格划界，见[内部与对外命名边界](#内部与对外命名边界) |
| 构建基础设施 | `bazel/` 工具链、规则、CI 与构建脚本统一使用项目无关的通用命名；产物与业务名由具体目标显式传入 |
| Android 与进程 | Android 管理所有 Employee Service，Supervisor 负责生命周期、级联回收与动态 FGS 租约；生产 Kotlin 调度收口至 `QueuedWork` 与 `Dispatchers.IO` |
| gVisor 与执行端 | Sentry 经原生 `platform/asl` 与 `shim` 协作，线协议单源定义于 `contracts/abi/go/hosted`，见 [asl 执行平台](../subsystems/kernel/asl-platform.md) |
| 文件与资源 | rootfs 由调用方提供并经 `decorfs` 承载；只读载荷打为无压缩 16 KiB EROFS 懒挂至 `/mnt/asl/`，按标签只读投影字体（`hostfonts`）与 CA 证书（`dev.asl.ca-certs`），见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| 安全与隐私 | 所有 Employee 共用应用 UID，仅执行线程安装轻量 seccomp；硬件扩展受运行期权限与 FGS 租约门禁保护，静态密钥由 AndroidKeyStore 加密，见[安全模型](security.md) |
| 升级 | 采用卸载重装、从空数据部署，不保留跨版本迁移与向后兼容层 |

### 内部与对外命名边界

| 维度 | 内部统一 `asl` / `ASL` | 对外旗舰 App 保留 `Rosetta` / `rosetta` |
|---|---|---|
| Kotlin 包与应用标识 | `com.github.asl.*`（`framework/`、`runtime/`、`devtools/`） | `com.github.asl.rosetta`（App 包名、`applicationId`、Provider authority） |
| 宿主原生库与 Rust crate | 点分 `.so`：`libasl.<domain>[.<part>].so`（共 13 个自研宿主库）；Cargo 包 `asl-*` / crate `asl_*`（执行端保留 `shim`） | 分发产物：`rosetta-{debug,release}.{apk,aab}`、`rosetta-{debug,release}-{base,split-*}.apk` |
| Guest 表面与系统符号 | 路径与变量 `/mnt/asl/`、`ASL_*`；客体库 `libasl.graphics.{egl,gbm,vulkan}.so`、`libasl.codec.vaapi.so`（`asl_drv_video.so` 符号链接）；守护进程与线程前缀 `asl-*`/`AslLayer-*` | —（不向客体暴露 `rosetta`） |
| 契约、标签与 CLI | Protobuf `contracts/proto/{asl,gobind,grpcjsb}/`、OCI 标签 `dev.asl.*`、头 `x-asl-token`、CLI 套接字与 context `asl` | 宿主 WebUI 进程名 `rosetta-webui`、字体路由 `/__rosetta_fonts/`、主题样式 ID `webui-app-theme` |
| 用户可见界面与 Git 坐标 | —（不向普通 App 用户暴露 `asl`） | App 名称/图标、Compose 与 WebUI 文案；仓库名、`go.mod` 模块路径、fork 分支名 `rosetta` |

---

## 已知限制

| 限制 | 影响 |
|---|---|
| 宿主页大小支持 | 支持 4 KiB 与 16 KiB 宿主页内核（容器客体虚拟页恒为 4 KiB；16 KiB 宿主经混合子页 4 KiB 虚拟化透明兼容，64 KiB 等其他宿主页暂不支持） |
| 不做 TTY 降级 | 宿主拒绝的终端 ioctl 原样返回错误 |
| 地址窗口 312 GiB | 宿主预留 320 GiB（含窗口上下各 4 GiB `PROT_NONE` 守卫），不支持 48 TiB 处的 `MAP_FIXED`；窗口上限受宿主连续 VA 空洞制约；`io_uring` 与 `nftables` 保持关闭 |
| 安全模型 | 所有 Employee 共用应用 UID；native 代码被攻破后不提供跨容器或 App 数据隔离，见[安全模型](security.md) |
| 网络 | DNS 经 `android_res_nsend` 透传全部 `IN` 类记录；`sandbox`/`bridge` 不转发远端 ICMP 错误且无组播/mDNS 与原始套接字，端口发布默认绑 `127.0.0.1`；`host` 模式不可 checkpoint 且无 `<1024` 特权端口，见[容器网络](../subsystems/kernel/network.md#限制) |
| Checkpoint 范围 | 开启 `graphics`/`codec`/`camera`/`bluetooth`/`usb`/`inference`/`fonts`、`--network host` 或多容器沙箱均不支持 checkpoint；`tpm` 支持热快照且绑定本机 KeyStore，见[契约与限制](../subsystems/kernel/checkpoint.md#契约与限制) |
| fork 成本 | 无空闲 executor 时需等待 Android 拉起新进程，复用仍有映射与页管理开销，见[验收结果](../results/acceptance.md#arm64-baseline) |
| 文件元数据操作 | rootfs/overlay 启用 `Exclusive` 缓存按 `attrEpoch` 做 `O(1)` 校验，常规增删零 `flock`；`Shared` bind 挂载仍需逐级重验，冷遍历与硬链接仍有桶锁开销，见[文件系统性能](../results/filesystem.md) |
| x86 / x86_64 与 Wine | 能力边界取决于 Linux Box64/Box32 兼容层、Wine ARM64EC/WoW64 仿真器与 `shim` x86/x64 前端，见 [x86 / x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)、[Wine 仿真器](../subsystems/execution/wine-compat.md)与 [shim 能力边界](../subsystems/execution/overview.md#能力边界) |
| 图形与硬件外设 | 硬件 Vulkan 探测要求 Vulkan ≥ 1.1（否则回落 GLES 3.2 + MobileGlues GL 4.0）；蓝牙基于公开 SDK，不开放原始 HCI 与 A2DP/HFP；USB 直通需逐设备经 Android 弹窗授权，内核占用设备的驱动解绑受 OEM SELinux 策略制约；摄像头与麦克风受运行期权限和后台 FGS 策略约束 |
