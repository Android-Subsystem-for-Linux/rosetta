# 仓库布局与模块职责

[文档目录](../README.md) · [总体架构](overview.md) · [构建](../development/building.md) · [术语表](../guide/glossary.md)

**App 是框架的调用方。核心运行时与执行端提供通用机制，不依赖 App 的业务代码、资源或示例配置；调用方更换 rootfs 或普通程序时，不需要修改框架。** 全仓采用**“12 顶层分类（Level 0）→ 内聚业务/能力模块（Level 1）→ 标准语言目录（Level 2）”**的三级治理规范，单向无环依赖方向由 Bazel `visibility` 与 `//bazel/lint:repo_layout_test` 强制守护，边界见[职责边界](../../AGENTS.md#框架与应用的职责边界)和[构建](../development/building.md)。

```mermaid
flowchart TB
    App["app/ 打包与审计中心<br/>10 Split · AAB · 单包 · app/artwork"] --> AppBase["app/base · base.apk<br/>MainActivity · Dashboard"]
    AppBase --> WebUiKt["app/webui/kotlin<br/>:webui · WebUiControl"]
    WebUiKt -->|"gobind"| WebUiGo["app/webui/go<br/>libasl.webui.so"]
    App -. "compressed_asset_dirs" .-> WebUiTs["app/webui/ts<br/>assets/webui/ · shell.ts"]
    AppBase --> AppFonts["app/fonts · ELF64 EROFS<br/>libasl.erofs.fonts.so"]
    AppBase --> Container["framework/container/{go,kotlin}<br/>mountspec · ContainerDriver · SentryControl"]
    AppBase --> EngineApi["runtime/engine/kotlin:api<br/>EngineControl 纯接口"]
    AppBase --> Startup["framework/startup<br/>并发启动 DAG"]
    AppDevTools["app/devtools · split_devtools<br/>DevToolsStageContributor"] --> AppBase
    AppDevTools --> DevTools["devtools/{kotlin,python}<br/>DevToolsProvider · Fat APE CLI"]
    AppGraphics["app/graphics · split_graphics<br/>DisplayDashboardActivity · HUD"] --> AppBase
    AppGraphics --> GfxClient["runtime/graphics/{kotlin,rust}/client<br/>DisplayActivity · DisplayClient"]
    AppGraphics --> Graphics["runtime/graphics/{kotlin,rust}/server<br/>GraphicsService · KMS · Kumquat"]
    App -. "base 聚合" .-> Sentry & Executor & Engine
    App -. "可选 Split 聚合" .-> AppGraphics & AppDevTools
    App -. "媒体 Split" .-> MediaExt["runtime/{audio,codec,camera}<br/>AudioService · CodecService · CameraService"]
    App -. "外设 Split" .-> DevExt["runtime/{bluetooth,tpm}<br/>BluetoothService · TpmService"]
    App -. "推理 Split" .-> InfExt["runtime/inference<br/>InferenceService · split_inference{,_qnn,_neuropilot}"]
    Engine["runtime/engine/{go,kotlin}<br/>EngineService · dockerd · containerd"] --> Container
    DevTools & MediaExt & DevExt & Graphics & InfExt --> Container
    subgraph Sentry["runtime/sentry/{go,kotlin}"]
        SK["sentry/kotlin · SentryService"] -->|"gobind"| SG["sentry/go · gVisor + decorfs"]
    end
    subgraph Executor["runtime/executor/{kotlin,rust}"]
        EK["executor/kotlin · ExecutorService"] -->|"UniFFI + NDK Binder"| ES["executor/rust · shim DBT"]
    end
    SK --> Container
    SG -. "IExecutor NDK Binder" .-> ES
    Engine & SG --> FwGo["framework/{decorfs,netstack,foundation/go}"]
    SK & Engine --> FwGobind["framework/gobind/{go,kotlin}"]
    SK & EK & Engine & MediaExt & DevExt & Graphics & InfExt --> ProcApi["framework/process/api<br/>EmployeeService · EmployeeFactory SPI"]
    AppBase --> Proc["framework/process/runtime<br/>SupervisorService · Room · Hilt · 虚拟槽位分派"]
    Proc --> ProcApi
    ProcApi & Proc & FwGobind & Container --> FwJni["framework/foundation/{kotlin,rust/jni}"]
    ProcApi & Container & EngineApi --> Binder["framework/binder<br/>@BinderService · BinderDiscovery"]
    Proc --> Startup
    MediaExt & Graphics --> FwMedia["framework/{media,ndk,dbus}"]
    DevExt & InfExt --> FwDbus["framework/dbus"]
    MediaExt & Graphics & DevExt & InfExt & ES --> Bindings["bindings/*<br/>第三方原生库独立共享库与安全绑定"]
    FwMedia & FwJni & Graphics & GCodec & GGraphics --> FwRs["framework/foundation/rust/core<br/>asl_foundation"]
    ES --- X["guest/xta64 · linux Box64/Box32 · wine ARM64EC/WoW64"]
    MediaExt --- GCodec["guest/codec/vaapi"]
    Graphics --- GGraphics["guest/graphics"]
    InfExt --- GInf["guest/inference"]
    Contracts["contracts/{proto,aidl,parcel,dbus,abi}<br/>全仓单一契约源"] --> Container & Sentry & Executor & Engine & FwGo & FwMedia & MediaExt & DevExt & Graphics & InfExt & DevTools & Bindings
    SlotGen["bazel/rules:process_manifest.bzl<br/>512 虚拟 Service 槽位清单与常量生成"] --> ProcApi & Proc
```

---

## 目录组织规范

本节为全仓唯一权威的目录治理规范，所有规则由 `//bazel/lint:repo_layout_test` 在 `bazel test //...` 中自动校验。

### 1. 顶层分类（Level 0）与无环依赖 DAG

除 Gradle Wrapper 目录 `gradle/` 外，仓库根限定为 **12 个封闭顶层目录**，禁止新增顶层目录或跨层反向依赖：

| 分组 | 顶层目录 | 职责定位 | 允许依赖的顶层目录 |
|---|---|---|---|
| 产品与入口 | `app/` | Rosetta Android App、Macrobenchmark、宿主原生 `app/webui/` 管理界面、共享字体镜像与 `app/artwork/` 设计源 | `runtime/`、`guest/`、`devtools/`、`framework/`、`bindings/`、`contracts/` |
| 产品与入口 | `devtools/` | 宿主开发者 CLI（`devtools/python/{common,cli}/`）与 `:supervisor` 调试提供器（`devtools/kotlin/`） | `framework/`、`contracts/`（零 `runtime/` 依赖） |
| 运行时与客体 | `runtime/` | 10 个平级宿主运行时域：`sentry/`、`executor/`、`engine/`、`graphics/`、`audio/`、`bluetooth/`、`camera/`、`codec/`、`inference/`、`tpm/` | `framework/`、`bindings/`、`contracts/`（10 个子域间双向零依赖） |
| 运行时与客体 | `guest/` | 打入 EROFS 挂至 `/mnt/asl/opt/*` 的 7 项 Linux ARM64 客体载荷：`audio/`、`codec/`、`glibc/`、`graphics/`、`inference/`、`init/`、`xta64/` | `framework/foundation/rust/core`、`contracts/` |
| 基础与契约 | `framework/` | 自研跨领域通用与容器框架：`foundation/`、`container/`、`binder/`、`hilt/`、`startup/`、`process/`、`gobind/`、`grpcjsb/`、`decorfs/`、`netstack/`、`dbus/`、`media/`、`ndk/` | `bindings/`、`contracts/` |
| 基础与契约 | `bindings/` | 外部第三方 C/C++ 原生库与 Prefab 独立共享库封装、ELF/许可证审计与安全绑定 | 仅外部 `@*` 与 `contracts/` |
| 基础与契约 | `contracts/` | 全仓跨语言/跨进程单一契约源：`proto/`、`aidl/`、`parcel/`、`dbus/`、`abi/{go,rust}/` | 仅外部 `@*`（零向上依赖） |
| 工程基础设施 | `bazel/` | 项目无关命名的构建规则、工具链、第三方 overlay、补丁与静态门禁 | — |
| 工程基础设施 | `tools/` | 离线构建期代码生成、打包器与 Android Studio 桥接，零产品依赖 | 仅 `contracts/` |
| 工程基础设施 | `tests/` | 独立测试、基准、上游测试接线与真机编排总控（`device/`），不进入产品 | 按需消费被测层 |
| 外部与文档 | `3rdparty/` | 8 个只读组织 fork 子模块（工作分支 `rosetta`），构建期零写入 | — |
| 外部与文档 | `docs/` | 六层读者文档、文档静态资产（`docs/assets/`：横幅、展板、矢量架构图与角色设定图）与临时 `todo/`，禁止放置 `BUILD.bazel` 或作为构建输入 | — |

### 2. 模块内语言目录规则（Level 1 → Level 2）

- **模块命名（Level 1）**：使用 `kebab-case` 按真实能力或业务域命名；不建 `compat/` 等无边界杂物目录。
- **多语言模块按语言分目录**：同时含 ≥ 2 种语言时，Level 2 使用完整小写标准语言名：`kotlin/`、`rust/`、`go/`、`python/`、`cpp/`、`c/`、`js/`、`ts/`（纯静态资源可选 `assets/`）。
- **单语言模块不套外壳**：仅有一种主语言的模块直接在模块根组织源码与子包；仅含 1–2 个薄 FFI 胶水文件归属主语言目录，独立 C/C++ 库实现才拆出 `cpp/` 或 `c/`。
- **语言内部惯例与 Kotlin 源根**：语言目录内部遵循该语言惯例；全仓所有非 `.kts` 的 `.kt` 文件位于 `src/{main,test,androidTest}/kotlin/` 下。
- **模块归属准入判断**：
  1. 跨语言/跨进程 Schema、AIDL、Parcel、D-Bus 或二进制线协议 → `contracts/`；
  2. 封装外部第三方 C/C++ 库或 Prefab → `bindings/`；
  3. 至少被两个域复用的自研通用机制 → `framework/`；
  4. 宿主运行时角色及其同域客户端 → `runtime/<domain>/`；
  5. 打入 EROFS 在 Linux 客体侧运行的二进制或配置 → `guest/<domain>/`；
  6. 仅服务于 Rosetta 产品壳（UI、内置控制台镜像、字体、视觉素材）→ `app/`；
  7. 仅在构建期、宿主开发机或测试编排中运行 → `tools/` 或 `tests/`。

---

## 各层模块清单

### 1. 应用与开发者工具（`app/`、`devtools/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `app/` | Bazel | 顶层分发打包与审计中心：权限/厂商库/FGS 清单聚合、Profile 打包、11 模块 AAB、10 Split APK、单包 APK 与全矩阵审计，见[构建指南](../development/building.md) |
| `app/base/` | Kotlin | `base.apk` 产品壳（零可选扩展代码依赖）：唯一入口 `MainActivity`、`MainStage`、WebUI 仪表盘 WebView 与同源 gRPC 宿主、启动任务与统一权限弹窗，见[App 与启动架构](app-ui.md) |
| `app/webui/` | Go、Kotlin、TypeScript | 宿主原生管理界面（含 `LICENSE.upstream` BSD-3-Clause）：`kotlin/` 声明非导出独立 `:webui` `LifecycleService`（非 `EmployeeService`，零依赖 `framework/process/` 与 `runtime/*`）；`go/` 经 `gobind` 编译 `libasl.webui.so`（SQLite、APK zip 静态与按区间 `go-erofs` 字体回退、Android 宿主指标）；`ts/` 为 SvelteKit 前端（并入原壳脚本 `shell.ts` 与单测），经 `compressed_asset_dirs` 打入 `assets/webui/`，见 [app/webui/AGENTS.md](../../app/webui/AGENTS.md) |
| `app/devtools/` | Kotlin | 归属 `split_devtools` 的轻量桥接模块，经 `MainStageContributor` SPI 与 `BinderDiscovery` 发布 `DisplayExtension` 端点 |
| `app/graphics/` | Kotlin | 归属 `split_graphics` 的显示前端子包（资源 ID `0x81`）：`DisplayActivityOverride`、`DisplayDashboardActivity`、显示转场与悬浮 HUD，见[App 与启动架构](app-ui.md) |
| `app/fonts/` | Bazel EROFS | 将 HarmonyOS Sans SC、JetBrains Mono Variable 与 fontconfig 配置经 `erofs_elf_so` 封装为 16 KiB 只读 `lib/arm64-v8a/libasl.erofs.fonts.so`（逻辑名 `fonts.erofs`），宿客同源复用 |
| `app/artwork/` | PNG | 构建期消费的 App 启动页肖像源文件（`mascot-splash-still.png`），生成 API 29–30 多密度 Android 资源（非构建品牌/角色图归档于 `docs/assets/mascot/`） |
| `app/benchmark/` | Kotlin | Macrobenchmark 冷启动基准，生成 `app/profiles/{baseline,startup}-prof.txt` 供 Release 构建打包 |
| `devtools/python/{common,cli}/` | Python | `common` 提供跨平台检测、ADB 与 HTTP/2 底座；`cli` 基于 `cosmo-python` 打出双架构 Fat APE `assets/host/devtools`，见[devtools 总览](../subsystems/devtools/overview.md) |
| `devtools/kotlin/` | Kotlin | 归属 `split_devtools` 的 `:supervisor` 调试提供器 `DevToolsProvider`（资源 ID `0x80`），经 `Supervisor` 与 `BinderDiscovery` 协作，零 `runtime/` 依赖 |

### 2. 通用框架与外部原生绑定（`framework/`、`bindings/`、`contracts/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `framework/foundation/` | Go、Kotlin、Rust | 跨语言基础底座：`kotlin` 含 `.split`/`.os`/`.net`/`.io`/`.uds`（含 `ProcessContext` 与 `AndroidCaCertStore`）；`rust/jni`、`go`（`logcat`/`proctitle`）与纯 `std` `rust/core`，见 [framework/AGENTS.md](../../framework/AGENTS.md) |
| `framework/container/` | Go、Kotlin | 容器领域契约层（零 Go/Rust 运行库依赖）：`go/mountspec` 路径常量、`kotlin:driver` SPI（`ContainerDriver`/`HostFontImage`）与 `kotlin:control` 控制接口 |
| `framework/binder/` | Kotlin | `@BinderService` 协程 Binder RPC（KSP2 生成、`BinderReplyRouter` `O(1)` 多路复用与双向取消）及无 Broker 服务发现 `BinderDiscovery`，见[Binder 协议](../subsystems/ipc/binder.md) |
| `framework/hilt/` | Kotlin | 跨 Split APK 全组件 Hilt 2.61 桥接运行时，配合 `tools/hilt-bridge` 让动态分包原生使用 `@AndroidEntryPoint` 与 `@HiltViewModel` |
| `framework/startup/` | Kotlin | 声明式并发启动 DAG 框架（`@Task`/`@Trigger`），支持按进程隔离路由、单飞缓存与传递失效，见[App 与启动架构](app-ui.md) |
| `framework/process/` | Kotlin | 通用多进程 Supervisor/Employee 框架（拆分为 `api/` 轻量契约与 `runtime/` 编排两个子模块）：Bazel 规则生成 512 虚拟槽位清单与常量，`SplitComponentFactory` `EmployeeServiceOverride` + Hilt `ProcessHiltModule` 直驱业务 `EmployeeService` 子类，Room（`supervisor.db`）与动态 FGS，见[服务与进程树](../subsystems/process/architecture.md) |
| `framework/gobind/` | Go、Kotlin | Go ↔ Kotlin 唯一共享双端运行时：`kotlin` 提供 `GoRuntime`、JNA 帧池与 `SystemCleaner` 回收；`go` 提供 C ABI 垫片、帧池与原生字节序编解码，见[原生绑定边界](../subsystems/ipc/native-bindings.md) |
| `framework/grpcjsb/` | Kotlin、TypeScript | 通用 WebView 同源 gRPC 桥接框架，基于 `grpcjsb/frame.proto` 提供 `@asl/grpcjsb`、`GrpcJsbServer` 与三级自适应 WebView 传输 |
| `framework/decorfs/` | Go | 零 gVisor 依赖的中立宿主存储与元数据引擎（256 桶锁、`AFS2`/`AFM2`、`l2s`、两级 Scrub），供 `engine` 与 `sentry` 共用，见 [decorfs](../subsystems/decorfs/overview.md) |
| `framework/netstack/` | Go | 零 gVisor 内核依赖的虚拟网络库：`netring` 共享内存网卡环与 `gateway` NAT 网关、DNS、多网络绑定及端口发布，见[容器网络](../subsystems/kernel/network.md) |
| `framework/ndk/` | Rust | `asl_ndk_compat`：收口 NDK API 29 图形/窗口 `bindgen` 绑定及运行期 `dlsym` 封装的高版本与私有 NDK 符号 |
| `framework/media/` | Rust | `asl_media`：跨进程媒体原语共享库（`MediaImageReader`、`AhbPool`、GLES3 `EglBlitter`、`RawMmap` 与同步围栏合并） |
| `framework/dbus/` | Rust | `asl_dbus`：无 `dbus-daemon` 的点对点 D-Bus（`zbus 6.7.0`）通用服务端底座 `P2pDbusServer`，支持 `SCM_RIGHTS` FD 传递 |
| `bindings/` | C/C++、Rust、Bazel | 13 个外部第三方原生库与 Prefab 独立共享库封装（`adrenotools`、`bluez`、`libtpms`、`oboe`、`onnxruntime`、`pulseaudio`、`qnn`、`neuropilot`、`sqlite`、`zstd` 等），见 [bindings/AGENTS.md](../../bindings/AGENTS.md) |
| `contracts/` | Protobuf、AIDL、Kotlin、Rust、Go | 全仓单一契约源：`proto/{asl,gobind,grpcjsb}/`、`aidl/executor/`、`parcel/`、`dbus/`（**7 模块 / 8 接口**，自动生成 Go 客户端）与 `abi/{go,rust}/` |

### 3. 运行时、客体载荷与工程基础设施（`runtime/`、`guest/`、`bazel/`、`tools/`、`tests/`、`3rdparty/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `runtime/sentry/` | Go、Kotlin | 容器内核域：gVisor 内核、薄 `decorfs`/`hostfonts` VFS、多 EROFS 懒挂载、`dev.asl.ca-certs` 同步、内置 USB 原始设备直通（`libasl.sentry.so`）与 `SentryService`，见 [runtime/sentry/AGENTS.md](../../runtime/sentry/AGENTS.md) |
| `runtime/executor/` | Kotlin、Rust | DBT 执行端域：Rust crate `shim`（A64 / x86 / x64 DBT、持久缓存与 `IExecutor` 服务端，`libasl.executor.so`）与 `ExecutorService`，见[执行引擎概览](../subsystems/execution/overview.md) |
| `runtime/engine/` | Go、Kotlin | 容器引擎域：进程内 `dockerd`/containerd/BuildKit 与扁平网桥（`libasl.engine.so`），Kotlin 拆出纯接口 `:api`（`EngineControl`）供 `app/base` 并行编译，`EngineService` 常驻运行，见[容器引擎](../subsystems/engine/overview.md) |
| `runtime/graphics/` | Kotlin、Rust + C++ | 图形域：`server/` 承载 `GraphicsService`、虚拟 DRM/KMS、`evdev`、Kumquat GPU 与 Tier 1/2 呈现；`client/` 承载前台 `DisplayActivity`、`DisplayClient` 与输入引擎，见[图形架构](../subsystems/graphics/architecture.md) |
| `runtime/audio/` | Kotlin、Rust、Assets | 音频域：组合 PulseAudio 与 Oboe 产 `libasl.audio.so`，注册按需单例 `AudioService` 与 `microphone` FGS，见[音频系统](../subsystems/media/audio.md) |
| `runtime/codec/` | Kotlin、Rust | 硬件视频编解码域：`libasl.codec.so` + Java `VideoDecoderHost` + Rust NDK `AMediaCodec` 编码器，注册按需单例 `CodecService`，见[硬件编解码](../subsystems/media/codec.md) |
| `runtime/camera/` | Kotlin、Rust | 摄像头域：`libasl.camera.so` + CameraX 1.7.0，提供 `/dev/video0..N` CPU/AHB 零拷贝多路扇出，注册按需单例 `CameraService` 与 `camera` FGS，见[摄像头](../subsystems/media/camera.md) |
| `runtime/bluetooth/` | Kotlin、Rust | 虚拟蓝牙域：基于公开 Android SDK 与 BlueZ 5.88 LGPL 产 `libasl.bluetooth.so`，注册按需单例 `BluetoothService`，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| `runtime/tpm/` | Kotlin、Rust | 虚拟 TPM 2.0 域：基于 `libtpms` 与 AndroidKeyStore 产 `libasl.tpm.so`，注册具名子服务 `TpmService` 与 `TpmDriver`，见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `runtime/inference/` | Kotlin、Rust | 宿主加速推理域：`kotlin/api` 厂商 SPI、`kotlin/core` `InferenceService`、`kotlin/{qnn,neuropilot}` 独立厂商分包与 Rust KServe v2 gRPC/`Shm1`，见[宿主加速推理](../subsystems/inference/overview.md) |
| `guest/` | Rust、C/C++、Assets | 7 项 ARM64 客体载荷（`audio`/`codec`/`glibc`/`graphics`/`inference`/`init`/`xta64`），经 `erofs_elf_so` 打入 `lib/arm64-v8a/libasl.erofs.{core,features.*}.so`（逻辑名 `core.erofs` / `features/*.erofs`），见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `bazel/` | Starlark、Python | 项目无关命名的通用构建规则、工具链、第三方 overlay、补丁与静态门禁，见[构建指南](../development/building.md) |
| `tools/` | Go、Kotlin、Rust、Python、JS | 19 个离线构建期工具，含 `gobind`、`erofs-packer`、`ffi-lint`、`hilt-bridge`、`ksp2-bridge`、`gradle-bridge`、`uniffi-bindgen`、`xta64-bindings` 等 |
| `tests/` | Python、Kotlin、Go、Rust | 15 个独立测试与真机编排套件，含 `device`、`desktop`、`inference`、`hosted`、`gobind`、`graphics`、`ntsync`、`split-smoke`、`upstream`、`wine` 等，见[测试索引](../testing/overview.md) |
| `3rdparty/` | — | 8 个只读组织 fork 子模块（工作分支 `rosetta`），见[第三方依赖](../development/third-party.md) |

运行时加载与线程治理遵守三条约束：

- **Go 单运行时约束**：受 Go `c-shared` 单进程单运行时限制，每个独立进程终生只承载单一 Go 运行时。`libasl.engine.so`、`libasl.sentry.so` 与 `libasl.webui.so` 经 `gobind` 独立编出，共用全 APK 唯一的 `//framework/gobind/kotlin` 运行时。
- **原生库懒加载**：各 Go 与 Rust 原生库在对应角色首次初始化时惰性加载，编译期模块依赖不触发底层运行时初始化。
- **Kotlin 线程池约束**：生产 Kotlin 代码的后台串行与并发调度统一收口至 `QueuedWork` 与 `Dispatchers.IO`，Android Lint `ForbiddenImport` 门禁禁止私建 `HandlerThread` 或 `Executors` 线程池。

---

## Kotlin 的分层

Kotlin 代码按四层自底向上组织，角色专用逻辑收口在各自角色类内，`EmployeeService` 只处理通用宿主流程，见[角色、进程树与管理链](../subsystems/process/architecture.md)：

| 层级 | 模块范围 | 职责定位 |
|---|---|---|
| **通用框架与契约层** | `framework/{foundation/kotlin,container/kotlin,binder,hilt,process,startup}`、`contracts/parcel/*` | 提供 Android 基础原语、容器业务 SPI、协程 Binder RPC、跨 Split Hilt 桥接、Supervisor/Employee 引擎（`process/api` 与 `process/runtime`）与并发启动 DAG |
| **服务扩展点** | `EmployeeService` / `ManagedSessionService` / `EmployeeFactory` / `EmployeeLaunchPolicy` | 业务服务直接继承零参 `EmployeeService`，以 `@AutoService(EmployeeFactory::class)` 注册并由 `ApkServiceLoader` 发现，经 Hilt `ProcessHiltModule` 注入 `EmployeeFactoryRegistry` 与 `EmployeeBirth` |
| **子系统服务层** | `runtime/*/kotlin`（10 域）与 `runtime/graphics/kotlin/client` | 仅依赖 `framework/process/api` 与 `framework/container/kotlin`，承载 10 类业务服务实现；10 个运行时域彼此零依赖 |
| **持久化记录层** | `framework/process/runtime`（`EmployeeStore` / `SupervisorDatabase` / `EmployeeSlotHandoff`） | 仅由 `:supervisor` 维护公共出生快照、父子关系与槽位交接文件；业务服务零 Room/Supervisor 依赖 |

---

## Go 的主要位置（单根 `go.mod` Monorepo）

全仓 Go 包归属仓库根 `go.mod`（`module github.com/Android-Subsystem-for-Linux/rosetta`，importpath 与仓库路径 1:1 映射；仅 `tools/stateify/go.mod` 独立隔离以避免与本地 gVisor fork 冲突）：

| 路径 | 内容 |
|---|---|
| `contracts/proto` | 跨语言 Go Protobuf 生成包（`:hosted_go`、`:gobind_ir_go`），见[原生绑定边界](../subsystems/ipc/native-bindings.md#protobuf-与二进制-abi-契约) |
| `contracts/abi/go/{hosted,netring}` | 跨组件共享内存协议与虚拟网卡环的 Go ABI 单源定义 |
| `framework/decorfs` | 零 gVisor 依赖的中立宿主存储与元数据引擎（256 桶锁、`AFS2`/`AFM2`、`l2s`、Scrub），见 [decorfs](../subsystems/decorfs/overview.md) |
| `framework/foundation/go/{logcat,proctitle}` | Go 侧 Android `liblog` / `stdioinit` 日志重定向与宿主 Linux 进程显示名设置 |
| `framework/gobind/go` | `package gobindrt`：Go ↔ Kotlin 纯 C ABI 绑定运行时、帧池与原生字节序编解码 |
| `framework/netstack/{netring,gateway}` | 共享内存虚拟网卡环、NAT 网关、UDP 批处理、全类型 DNS、多网络绑定与端口发布，见[容器网络](../subsystems/kernel/network.md) |
| `framework/container/go/mountspec` | `/mnt/asl` 挂载路径与镜像名纯常量，供 `engine` 与 `sentry` 共用 |
| `app/webui/go` | 宿主原生 WebUI 后端（`libasl.webui.so`）：Echo v5/Huma API、SQLite 单一 schema、APK zip 与 `go-erofs` 静态/字体回退、Android 宿主指标与两阶段恢复，见 [app/webui/AGENTS.md](../../app/webui/AGENTS.md) |
| `runtime/engine/go` | 容器引擎（`libasl.engine.so`）：进程内 `dockerd`/containerd、能力装配、解层与扁平网桥，见[容器引擎](../subsystems/engine/overview.md) |
| `runtime/sentry/go/pkg/roles/sentry` | Sentry 角色与 `Boot` 导出入口（`libasl.sentry.so`），见[原生绑定边界](../subsystems/ipc/native-bindings.md) |
| `runtime/sentry/go/pkg/sentry/boot` | 容器启动装配、挂载表、CA 证书同步、图形/编解码环境变量、网络与 checkpoint/restore，见[内核能力](../subsystems/kernel/capabilities.md) |
| `runtime/sentry/go/pkg/sentry/platform/asl` | 树外原生 `platform/asl` 执行平台、共享协议区与空闲 executor 复用池，见 [asl 执行平台](../subsystems/kernel/asl-platform.md) |
| `runtime/sentry/go/pkg/sentry/extensions/` | 树外虚拟设备扩展：`binfmt`、`bluetooth`、`ntsync`、`usb`、`v4l2`、`vinput`、`virtgpu`、`vtpm`、`xta64` 及公共 `internal/hostdev` |
| `runtime/sentry/go/pkg/sentry/fsimpl/{decorfs,hostfonts}` | 薄 gVisor VFS 适配层：`decorfs`（`Exclusive`/`Shared` 缓存）与零常驻 FD 只读 `hostfonts` 系统字体挂载 |
| `runtime/sentry/go/pkg/hosted/` | 共享字节流、映射 FD 关联、NDK Binder 控制与地址空间代理，见[Executor 通道](../subsystems/ipc/executor-channel.md) |
| `runtime/sentry/go/assets` | 多 EROFS `Resources`/`ResourceManager` 与内存后端 `MemoryResources`，交付 `core.erofs`、`fonts.erofs` 与 `features/*.erofs` 的 `(fd, offset, length)` 切片，见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) |

---

## 虚拟槽位清单生成

```mermaid
flowchart TB
    Rule["bazel/rules:process_manifest.bzl<br/>process_slot_manifest(count=512)"] --> Manifest["AndroidManifest.xml<br/>512 个非导出虚拟 Service 槽位<br/>EmployeeSlot0..511 -> :employee0..511"]
    Rule --> Consts["EmployeeSlotManifest<br/>COUNT / CLASS_PREFIX / PROCESS_PREFIX"]
    Manifest --> SCF["SplitComponentFactory<br/>EmployeeServiceOverride.instantiate"]
```

Bazel 规则 `//bazel/rules:process_manifest.bzl` 在构建期确定性生成 512 个非导出虚拟 `<service>` 清单声明与零反射常量对象 `EmployeeSlotManifest`（不再为 512 个槽位生成 512 个空壳 Service 类或维护专用 KSP 处理器）。统一组件池上限 512，所有服务类型共用，不预启动进程，运行期由 `SplitComponentFactory` + `EmployeeServiceOverride` 拦截并直接实例化对应 `EmployeeService` 子类，详见[服务、进程树与管理链](../subsystems/process/architecture.md)。
