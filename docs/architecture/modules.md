# 仓库布局与模块职责

[文档目录](../README.md) · [总体架构](overview.md) · [构建](../development/building.md) · [术语表](../guide/glossary.md)

**App 是框架的调用方。核心运行时与执行端提供通用机制，不依赖 App 的业务代码、资源或示例配置；调用方更换 rootfs 或普通程序时，不需要修改框架。** 全仓采用**“12 顶层分类（Level 0）→ 内聚业务/能力模块（Level 1）→ 标准语言目录（Level 2）”**的三级治理规范，单向无环依赖方向由 Bazel `visibility` 与 `//bazel/lint:repo_layout_test` 强制守护，边界见[职责边界](../../AGENTS.md#框架与应用的职责边界)和[构建](../development/building.md)。

```mermaid
flowchart TB
    App["app/（打包与审计中心）· 10 Split / AAB / 单包 · app/arcane · app/artwork"] --> AppBase["app/base/（base.apk）· 产品入口<br/>@HiltAndroidApp · MainActivity · Dashboard"]
    AppBase --> Container["framework/container/{go,kotlin}<br/>mountspec · ContainerDriver* · HostFontImage* · SentryControl"]
    AppBase --> EngineApi["runtime/engine/kotlin:api<br/>EngineControl（纯接口，零 gobind）"]
    AppBase --> Startup["framework/startup<br/>并发启动 DAG 框架"]
    AppDevTools["app/devtools/（split_devtools）<br/>DevToolsStageContributor（MainStageContributor SPI）"] --> AppBase
    AppDevTools --> DevTools["devtools/{kotlin,python/{common,cli}}<br/>DevToolsProvider（:boss） · Fat APE CLI"]
    AppDisplay["app/display/（split_display）<br/>DisplayActivityOverride · DisplayDashboardActivity · HUD"] --> AppBase
    AppDisplay --> DispClient["runtime/display/{kotlin,rust}/client<br/>DisplayActivity · DisplayClient · libasl.display.client.so"]
    AppDisplay --> Display["runtime/display/{kotlin,rust}/server + guest/graphics<br/>DisplayRole · KMS · evdev · Kumquat"]
    App -. "base 打包聚合" .-> Sentry & Executor & Engine
    App -. "可选 Split 打包聚合" .-> AppDisplay & AppDevTools
    App -. "可选媒体 Split" .-> MediaExt["runtime/{audio,codec,camera}/{kotlin,rust}<br/>AudioRole · CodecRole · CameraRole"]
    App -. "可选外设 Split" .-> DevExt["runtime/{bluetooth,tpm}/{kotlin,rust}<br/>BluetoothRole · TpmRole"]
    Engine["runtime/engine/{go,kotlin}<br/>EngineRole · dockerd · containerd · libasl.engine.so"] --> Container
    DevTools --> Container
    MediaExt & DevExt & Display --> Container
    subgraph Sentry["runtime/sentry/{go,kotlin}"]
        SK["runtime/sentry/kotlin（Kotlin）<br/>SentryRole · 进程内 ProxyAssetFds.Pool"]
        SG["runtime/sentry/go（Go）<br/>gVisor Kernel · fsimpl/decorfs · libasl.sentry.so"]
        SK -->|"gobind_android_library"| SG
    end
    subgraph Executor["runtime/executor/{kotlin,rust}"]
        EK["runtime/executor/kotlin（Kotlin）<br/>ExecutorRole"]
        ES["runtime/executor/rust（Rust）<br/>executor DBT · libasl.executor.so"]
        EK -->|"UniFFI + JNA 构造 NDK Binder"| ES
    end
    SK --> Container
    SG -. "运行期 IExecutor NDK Binder" .-> ES
    Engine & SG --> FwGo["framework/{decorfs,netstack} · framework/foundation/go<br/>宿主存储 · 虚拟网络 · logcat/stdio · proctitle"]
    SK & Engine --> FwGobind["framework/gobind/{go,kotlin}<br/>Kotlin JNA 运行时 · gobindrt Go 运行时"]
    SK & EK & Engine & MediaExt & DevExt & Display --> Proc["framework/process/runtime<br/>Boss · EmployeeService · Role SPI · 动态 FGS"]
    Proc & FwGobind & Container --> FwJni["framework/foundation/{kotlin,rust/jni}<br/>Android 基础底座 · JNA NDK · libasl.foundation.jni.so"]
    Proc & Container & EngineApi --> Binder["framework/binder<br/>@BinderService 协程 Binder RPC"]
    Proc --> Startup
    MediaExt & Display --> FwMedia["framework/{media,ndk,dbus}<br/>AhbPool · MediaImageReader · EglBlitter · P2pDbusServer"]
    MediaExt & Display & DevExt & ES --> Bindings["bindings/{adrenotools,bluez,game-activity,libtpms,libyuv,mimalloc,neuropilot,oboe,onnxruntime,pulseaudio,qnn,zstd}<br/>外部第三方原生库独立共享库与安全绑定"]
    FwMedia & FwJni & Display & GCodec & GGraphics --> FwRs["framework/foundation/rust/core<br/>asl_foundation（纯 std 零依赖 sync 底座）"]
    ES --- X["guest/xta64（linux: Box64/Box32 · wine: ARM64EC/WoW64）<br/>x86 / x64 单层翻译兼容层"]
    MediaExt --- GCodec["guest/codec/vaapi<br/>libasl.codec.vaapi.so"]
    Display --- GGraphics["guest/graphics<br/>EGL · GBM · Vulkan · asl-guest-agent"]
    Contracts["contracts/{proto,aidl,parcel,dbus,abi}<br/>全仓单一契约源（零向上依赖）"] --> Container & Sentry & Executor & Engine & FwGo & FwMedia & MediaExt & DevExt & Display & DevTools & Bindings
    KSP["framework/process/{annotations,ksp}<br/>512 个 Service + 索引 + manifest"] --> Proc
```

---

## 目录组织规范

本节为全仓唯一权威的目录治理规范，所有规则均由 `//bazel/lint:repo_layout_test` 在 `bazel test //...` 中自动校验。

### 1. 顶层分类（Level 0）与无环依赖 DAG

除 Gradle Wrapper 元数据 `gradle/` 外，仓库根严格限定为 **12 个封闭顶层目录**，禁止随意新增顶层目录或跨层反向依赖：

| 分组 | 顶层目录 | 职责定位 | 允许依赖的顶层目录 |
|---|---|---|---|
| 产品与入口 | `app/` | Rosetta Android App（Compose UI、Hilt 装配、Macrobenchmark、内置 `app/arcane/` OCI 镜像、视觉设计源 `app/artwork/`） | `runtime/`、`guest/`、`devtools/`、`framework/`、`bindings/`、`contracts/` |
| 产品与入口 | `devtools/` | 宿主开发者 CLI（`devtools/python/{common,cli}/`）与 `:boss` 接入提供器（`devtools/kotlin/`） | `framework/`、`contracts/`（零 `runtime/` 依赖） |
| 运行时与客体 | `runtime/` | 按业务域划分的 10 个平级宿主运行时角色：`sentry/`、`executor/`、`engine/`、`display/`、`audio/`、`bluetooth/`、`camera/`、`codec/`、`inference/`、`tpm/` | `framework/`、`bindings/`、`contracts/`（全部 10 个 `runtime/<domain>/` 之间双向零依赖；不依赖 `app/`、`devtools/`、`guest/`） |
| 运行时与客体 | `guest/` | 打入 `assets/core.erofs` 与 `assets/features/{audio,codec,display,inference}.erofs`（挂至 `/mnt/asl/opt/*`）的 7 项 Linux ARM64 客体载荷：`audio/`、`codec/`、`glibc/`、`graphics/`、`inference/`、`init/`、`xta64/` | `framework/foundation/rust/core`、`contracts/`（零 `runtime/`/`app/`/`devtools/` 依赖） |
| 基础与契约 | `framework/` | 自研跨领域通用与容器业务框架：`foundation/`、`container/`、`binder/`、`hilt/`、`startup/`、`process/`、`gobind/`、`grpcjsb/`、`decorfs/`、`netstack/`、`dbus/`、`media/`、`ndk/` | `bindings/`、`contracts/`（零 `runtime/`/`guest/`/`devtools/`/`app/` 依赖） |
| 基础与契约 | `bindings/` | 外部第三方 C/C++ 原生库与 Jetpack Prefab 封装（独立 `.so` 编译、ELF/许可证审计与 `bindgen`/`cxx` 绑定） | 仅外部 `@*` 与 `contracts/`（零 `framework/` 及以上依赖） |
| 基础与契约 | `contracts/` | 全仓跨语言/跨进程单一契约源：`proto/`、`aidl/`、`parcel/`、`dbus/`、`abi/{go,rust}/` | 仅外部 `@*`（DAG 最底层，零向上依赖） |
| 工程基础设施 | `bazel/` | 通用构建规则、工具链、第三方 overlay、补丁与静态门禁（项目无关命名） | — |
| 工程基础设施 | `tools/` | 离线构建期代码生成、打包器与 Android Studio Gradle 桥接（纯构建期工具链，零产品依赖） | 仅 `contracts/`（零白名单、零向上依赖） |
| 工程基础设施 | `tests/` | 独立于产品模块的真机测试/基准编排总控（`device/`）、集成测试、基准套件与上游测试接线（`devtools/`、`gobind/`、`graphics/`、`guest-erofs/`、`hilt/`、`hosted/`、`interop/`、`ntsync/`、`split-smoke/`、`bench/`、`upstream/`） | 按需消费被测层 |
| 外部与文档 | `3rdparty/` | 9 个只读组织 fork 子模块（工作分支 `rosetta`），构建期零写入 | — |
| 外部与文档 | `docs/` | 六层读者文档（`guide/`、`architecture/`、`subsystems/`、`development/`、`testing/`、`results/` + 临时 `todo/`），零 `BUILD.bazel` / 构建输入 | — |

### 2. 模块内语言目录规则（Level 1 → Level 2）

- **模块命名（Level 1）**：使用 `kebab-case` 按真实能力或业务域命名；禁止建立 `compat/` 等无边界杂物抽屉。
- **多语言模块必须按语言分目录**：模块同时包含 ≥ 2 种编程语言时，Level 2 必须使用完整小写标准语言名：`kotlin/`、`rust/`、`go/`、`python/`、`cpp/`、`c/`、`js/`、`ts/`（可选 `assets/` 存放纯静态资源）。禁用 `android/`、`native/`、`jvm/`、`rs/`、`rt/`、`extract/`、`codegen/`、`shim-device/` 等含混或缩写目录名。
- **单语言模块不套多余 `<lang>/` 外壳**：仅有一种主语言的模块（如 `framework/decorfs/`、`framework/process/`、`bindings/oboe/`、`tools/erofs-packer/`）直接在模块根组织源码与子包，避免无意义的 `go/go` 或单文件 crate 嵌套。
- **薄 FFI 胶水归主语言**：仅含 1–2 个为 `cgo`/`cxx`/`bindgen`/内联汇编服务的 `.c`/`.cc`/`.h`/`.S` 文件留在主语言目录下；只有包含独立 C/C++ 库实现时（如 `bindings/bluez/{cpp,rust}/`）才拆出 `cpp/` 或 `c/`。
- **语言内部惯例与 Kotlin 源根**：语言目录内部按该语言原生惯例组织（Rust Cargo member、Go package、Kotlin 多子模块、Python `src/`）。全仓所有非 `.kts` 的 `.kt` 文件必须放在 `src/{main,test,androidTest}/kotlin/` 下，禁止 `src/*/java/**/*.kt` 或散落根目录。
- **模块归属准入判断**：
  1. 跨语言/跨进程 Schema、AIDL、Parcel、D-Bus 或二进制线协议 → `contracts/`；
  2. 封装外部第三方 C/C++ 库或 Prefab（被 ≥ 2 个 `.so` 共用或上游为独立 `.so`）→ `bindings/`；
  3. 至少被两个域复用的自研通用机制（零业务耦合）→ `framework/`；
  4. 宿主运行时角色及其同域客户端 → `runtime/<domain>/`；
  5. 打入 `core.erofs` 或 `features/*.erofs` 在 Linux 客体侧运行的二进制或配置 → `guest/<domain>/`；
  6. 仅服务于 Rosetta 产品壳（UI、内置控制台镜像、图标/设计稿）→ `app/`；
  7. 仅在构建期、宿主开发机或测试编排中运行 → `tools/` 或 `tests/`。

---

## 各层模块清单

### 1. 应用与开发者工具（`app/`、`devtools/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `app/` | Bazel 打包与审计 | 顶层分发打包中心：纯清单权限聚合（`feature_permissions`）、公开厂商库声明聚合（`feature_native_libs`）、`BossService` FGS 聚合（`boss_fgs_manifest`）、Baseline/Startup Profile（`app/profiles/`）、11 模块 AAB / `base` + 10 Split APK / 单包 APK / `rosetta_android_test` 打包、产物导出与全矩阵审计门禁（保持 `//app:rosetta_*` 外部坐标稳定） |
| `app/base/` | Kotlin（Compose / Hilt） | `base.apk` 壳层（零 10 扩展代码依赖）：唯一清单入口 `MainActivity`（经 `SplitComponentFactory` 按 `ActivityOverride` SPI 在装有 `split_display` 时直出 `DisplayDashboardActivity`，缺失时原生回落 `MainActivity`）、`MainStage`（经 `MainStageContributor` SPI 按需挂载可选扩展）、仪表盘 WebView（`DashboardHost` + `framework/grpcjsb` `GrpcJsbServer` 承载 `DashboardService` / `DashboardHostService` 与 `SplitHandlerRegistry` / `DashboardServiceContributor`，嵌入 `//app/shell-bridge:shell_bridge_js` 产出的 `assets/dashboard/shell_bridge.js`）、`DashboardStartupTasks`、统一权限弹窗、DataStore、静态资源/Haze AAR 与单测/仪器测试；核心框架不感知 Arcane |
| `app/shell-bridge/` | TypeScript | 根 pnpm monorepo 成员（`@rosetta/shell-bridge`），通过 `"workspace:*"` 消费 `@asl/grpcjsb` 与 `//contracts/proto:dashboard_ts`，编译打包仪表盘 WebView 壳脚本 `assets/dashboard/shell_bridge.js`（降级至 `chrome74`）及对应 Node 单测 |
| `app/devtools/` | Kotlin | 打包进 `split_devtools` 的轻量桥接模块（零 Hilt、零 `framework/process` 依赖）：提供 `@AutoService(MainStageContributor::class)` `DevToolsStageContributor`，经 `BinderDiscovery.instance.publish` 将主进程 `MainStage` 发布为 `DisplayExtension` 端点 |
| `app/display/` | Kotlin（Compose / Hilt） | 打包进 `split_display` 的显示前端子包（含独立 `res/` 多语言文案与矢量图标，按分包资源 ID `0x81` 打包）：提供 `DisplayActivityOverride` SPI、`@AndroidEntryPoint DisplayDashboardActivity`（经 `hilt_feature_bridge` + `FeatureHiltBridge` 对接 `base` 的 `BaseSingletonBridge`/`BaseActivityBridge`）、`DisplayStageExtensionImpl`（`@Binds`）、`DisplayBridgeServiceImpl` + `DisplayGrpcServiceContributor`（实现 `DashboardServiceContributor` SPI 暴露 `asl.dashboard.DisplayBridgeService`）、`DisplayPreferences`、转场状态机与悬浮 HUD |
| `app/arcane/` | Bazel OCI | 通过 `local_path_override` 消费 fork 原生 Bazel 目标 `@arcane//backend/cmd:arcane`，经只读 `frontend_overlay` 将 `framework/grpcjsb/ts` 与生成的 TS Proto 注入构建沙箱，封装内置 `rosetta/ui` `linux/arm64` OCI 镜像（`ui-image.{tar,json}`），仅对 `//app:__pkg__` 可见 |
| `app/fonts/` | Bazel EROFS | 打包 `HarmonyOS Sans SC`（6 字重）、`JetBrains Mono Variable` 与 `conf.d/60-asl-host-fonts.conf` 为单一无压缩 16 KiB 镜像 `assets/fonts.erofs`（`ZIP_STORED`），同时供宿主 Compose/WebView（经 `ErofsArchive`）与容器（经 `RosettaFontImage` SPI 挂至 `/mnt/asl/opt/fonts/host/bundled`）复用 |
| `app/artwork/` | SVG / PNG | App 启动图标、主题图标与自适应前景矢量源文件（构建期生成 Android 资源，不再驻留 `docs/`） |
| `app/benchmark/` | Kotlin（Macrobenchmark） | Baseline/Startup Profile 生成器与冷启动基准，产出 `app/profiles/{baseline,startup}-prof.txt` 供 Release 构建打包 |
| `devtools/python/{common,cli}/` | Python | 开发者宿主工具：`common` 承载 `devtools/python/cli` 与 `tests/device` 复用的跨平台检测、ADB 与 HTTP/2 `CONNECT` 底座；`cli` 基于 `cosmo-python` + 根 `uv` Workspace 打包双架构纯 Python Fat APE（`docker` / `runsc` / `display`），作为 `assets/host/devtools` 打入可选 `split_devtools`（全量单包一并聚合） |
| `devtools/kotlin/` | Kotlin | 归属可选 `split_devtools` 的 `:boss` 调试入口 `DevToolsProvider`（`/host/devtools`、`/attach`、`/help`，含独立 `res/` 多语言 `/help` 文案，按分包资源 ID `0x80` 打包）、`DevToolsSession`/`DevToolsCommand`/`BossConnector` 与 `DisplayExtension` 契约，经 `Boss`、`BinderDiscovery` 与 `framework/container/kotlin:control` 协作（零 `runtime/` 依赖） |

### 2. 通用框架与外部原生绑定（`framework/`、`bindings/`、`contracts/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `framework/foundation/{go,kotlin,rust/{core,jni}}/` | Go、Kotlin、Rust | 跨语言基础底座：`kotlin`（`com.github.asl.foundation.*`）与 `rust/jni`（零 Tokio `libasl.foundation.jni.so`，UniFFI 0.33）按子包提供 `.split`（双路 `ApkServiceLoader`、`SplitServiceCache<T>`、`FeatureNotInstalledException`、通用 `SplitComponentFactory` + `ActivityOverride` SPI）、`.os`（抽象 `BaseContentProvider`、`RuntimePermission`/`RuntimePermissionRegistry`、`DeviceSocInfo`、`KeyStoreEnvelope`、`QueuedWork`、`DefaultScheduledExecutor`、`SystemCleaner`、`ProcessContext` 与 JNA `LibAndroid`/`LibBinderNdk`）、`.io`（`ProxyAssetFds`、`ErofsArchive`、`ZstdTarExtractor`、`ZstdBundle`/`ZstdBundles`（Split APK 按需原子解压与卸载孤儿回收）与共享内存通道）与 `.uds` Rust AF_UNIX Socket；`go/{logcat,proctitle}` 提供 Android `liblog`、`stdioinit` 与宿主进程显示名；`rust/core`（`asl_foundation`，纯 `std`、`#![forbid(unsafe_code)]`）提供宿客共享的不中毒锁原语 |
| `framework/container/{go,kotlin}/` | Go、Kotlin | 容器领域业务框架（零 Go/Rust 运行库依赖，保证全仓 10 个 `runtime/*` 域、`devtools/` 与 `app/base` 全量并行编译）：`go/mountspec`（纯 `/mnt/asl` 挂载路径与多 EROFS 镜像名常量，零依赖）；`kotlin:driver`（包 `com.github.asl.container`，零 KSP：`ContainerDriver`/`DriverPlan`/`SingletonContainerDriver`/`SingletonDispatcher`/`SingletonPeeker`/`ContainerDriverRegistry`/`HostFontImage`/`HostFontImageRegistry` 与 R8 保留规则）；`kotlin:control`（仅 `binder/ksp`：`SentryControl`/`SentryListener`/`ExecSessionControl`/`ExecSessionListener`/`ExecSessionWatcher`） |
| `framework/binder/` | Kotlin | 通用 Kotlin 协程 Binder RPC 与去中心化发现框架（`annotations` / `ksp` / `runtime` / `discovery`）：纯 Kotlin `@BinderService` / `@Oneway` 接口，KSP2 生成实现 `BinderServiceDescriptor<T>` 的强类型 `*Binder`（`Proxy`/`Stub`）；`runtime` 保持零 `foundation` 依赖，提供进程级单例 `BinderReplyRouter` 多路复用 `suspend` 回包、双向 `TX_CANCEL` 与 `BinderCallbackRegistry`；`discovery`（`com.github.asl.binder.discovery`）提供零 Manifest、按角色懒注册的无 Broker 同 UID 服务发现 `BinderDiscovery` |
| `framework/hilt/` | Kotlin | 跨 Split APK 全组件 Hilt 2.61 桥接运行时（`com.github.asl.hilt`）：提供 `FeatureHiltContributor` SPI、`FeatureHiltBridge`（`inject` / `wrapViewModelFactory`）、`FeatureHiltContext` / `FeatureHiltViewModelContext`、`ApplicationContextEntryPoint` 与 `RetainedLifecycleEntryPoint`，配合 `tools/hilt-bridge` 让 Split 内原生使用全部 `@AndroidEntryPoint`、`@HiltViewModel` 与作用域 |
| `framework/startup/` | Kotlin | 声明式并发启动 DAG 框架（`annotations` / `core` / `hilt` / `ksp`）：支持 `@Task`/`@Trigger` 按进程路由、单飞缓存与传递失效 |
| `framework/process/` | Kotlin | 通用多进程 Boss/Employee 框架（`annotations` / `ksp` / `runtime`）：KSP2 生成 512 槽位 Service 子类、零反射索引与清单；`runtime`（零 Protobuf 依赖）提供 `BossService`（纯 Employee 进程树）、`BossClient`、`BossFgsController`、`EmployeeService`、`EmployeeHostBridge`、`RoleLaunchPolicy`、进程树、Room（`boss.db`）与 SPI 注册表 |
| `framework/gobind/{go,kotlin}/` | Go、Kotlin | 跨语言 Go ↔ Kotlin 共享双端运行时：`kotlin` 提供全 APK 唯一的 `GoRuntime`（JNA 5-callback、单进程单 Go 库加载守卫）、8 槽有界无锁池 `GoCallFrame`、`GoBufferWriter`/`GoBufferReader` 与 `GoException`；`go`（`package gobindrt`）提供 LP64 C ABI 垫片、`sync.Pool` 帧池与原生字节序编解码 |
| `framework/grpcjsb/{kotlin,ts}/` | Kotlin、TypeScript | 通用 WebView gRPC 桥接框架：基于 `contracts/proto/grpcjsb/frame.proto` 多路复用帧（含截止期传播），TS 侧拆分零帧协议依赖的 `@asl/grpcjsb` 客户端库（`GrpcJsbChannel` + `GrpcJsbTransport`）与唯一共享 `bootstrap.js` 线协议运行时；Kotlin 侧拆分纯公开 API `GrpcJsbServer : io.grpc.Server` / 泛型 `SplitHandlerRegistry`（`GrpcJsbServiceSpi`）与 `.webview` 三级自适应 `AndroidWebViewGrpcJsbBridge`（统一 `WebViewOriginPolicy`、资产脚本缓存与 `<head>` 回退注入） |
| `framework/decorfs/` | Go | 零 gVisor 依赖的中立宿主文件系统存储与元数据引擎（`Host`/`HostFile`、256 桶锁、`AFS2`/`AFM2`、`l2s`、`Scrub` 与 `internal/statx` API 29 回退），供 `runtime/engine/go` 与 `runtime/sentry/go` 共用 |
| `framework/netstack/` | Go | 中立用户态虚拟网络库（零 gVisor 内核依赖）：`netring` 共享内存虚拟网卡环与 `gateway` 多网桥共享/沙箱 NAT 网关、DNS 与端口发布转发 |
| `framework/ndk/` | Rust | `asl_ndk_compat`：收口 NDK API 29 `ASurfaceControl`/`EGL`/`GLES3`/`AHardwareBuffer` `bindgen` 绑定及运行期 `dlsym` 封装的超 API 29 与私有 NDK 符号（ADPF、`AHardwareBuffer_getNativeHandle` 等） |
| `framework/media/` | Rust | `asl_media`：跨进程媒体原语共享库（`runtime/{codec,camera,display}/rust` 共用），提供 `MediaImageReader`/`OwnedAImage`、`AhbPoolSender`/`AhbPoolReceiver`、GLES3 `EglBlitter`、`RawMmap` 与 `SYNC_IOC_MERGE` 辅助 |
| `framework/dbus/` | Rust | `asl_dbus`：点对点 D-Bus（`zbus 6.7.0`，无 `dbus-daemon`，支持 `AuthMode::External`/`Anonymous` 与 `SCM_RIGHTS` FD 传递）通用服务端底座 `P2pDbusServer`（重导出 `contracts/dbus` `errno` 映射） |
| `bindings/bluez/{cpp,rust}/` | C++ / C、Rust | 上游 BlueZ 5.88 `LGPL-2.1-or-later` 7 份共享核心源码与自研 epoll/timerfd 反应堆编为独立 16 KB 对齐 `libbluez_shared.so`，含 `bluez_license_audit_test` 零 GPL-2.0+ 门禁与 `bindgen` 封装 `asl_bluez` |
| `bindings/{adrenotools,game-activity,libtpms,libyuv,mimalloc,neuropilot,oboe,onnxruntime,pulseaudio,qnn,zstd}/` | Rust / C++ / Bazel | 外部第三方原生库与 Jetpack/Maven AAR 独立共享库编译、ELF 审计与 `bindgen`/`cxx` 绑定：`adrenotools`（4 `.so`）、`game-activity`（Jetpack 4.4.2 Prefab）、`libtpms`（`libcrypto.so` + `libtpms.so`）、`libyuv`（`libyuv.so`）、`mimalloc`（`libmimalloc.so`）、`neuropilot`（`onnxruntime-ep-neuropilot` v0.4.0 预编译双 `.so`，仅入 `split_inference_neuropilot`）、`oboe`（Oboe 1.11.2 `liboboe.so`）、`onnxruntime`（ORT 1.32.0 `libonnxruntime.so`）、`pulseaudio`（PulseAudio 17.0 / `libsndfile` / `speexdsp` 共 6 `.so`）、`qnn`（QNN EP 2.9.0 + QNN Runtime 2.53.0 11 个已审计 ARM64 `.so` + 7 个 Skel 固实压缩包 `skel.tar.zst` 与 `libcdsprpc.so` 审计桩，仅入 `split_inference_qnn`）、`zstd`（`libzstd.so` 字典单块与流式解压） |
| `contracts/{proto,aidl,parcel,dbus,abi}/` | Protobuf、AIDL、Kotlin、Rust、Go | 全仓单一契约源：`proto/asl/{dashboard,devtools,hosted}/`、`proto/gobind/ir.proto` 与 `proto/grpcjsb/frame.proto`、`aidl/executor/`（唯一 `IExecutor.aidl`）、`parcel/{process,hosted,display}/`（3 套纯跨进程 `Parcelable` IPC DTO）、`dbus/`（5 套 P2P D-Bus 接口与共享 `errno` 映射，自动内省生成 Go 客户端）、`abi/go/{hosted,netring}/` 与 `abi/rust/{input,kms,shim}/` |

### 3. 运行时、客体载荷与工程基础设施（`runtime/`、`guest/`、`bazel/`、`tools/`、`tests/`、`3rdparty/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `runtime/sentry/` | Go、Kotlin | 容器内核域：`go`（gVisor 内核、薄 `fsimpl/decorfs` 与只读零常驻 FD `fsimpl/hostfonts` VFS 适配层、多 EROFS `Resources` 与 `/mnt/asl` `0555` 动态只读骨架、`libasl.sentry.so`）；`kotlin`（包 `com.github.asl.sys.sentry`，`SentryRole`、`SentryEndpoint`、`SentryHostBinderAdapter`、`SentryChildBindings`，进程内直接持有 `ProxyAssetFds.Pool` 代理 EROFS 镜像，零 `runtime/*` 兄弟依赖） |
| `runtime/executor/` | Kotlin、Rust | DBT 执行端域：`rust`（Cargo crate `shim`，A64/x64 DBT、持久缓存与 `IExecutor` NDK Binder 服务端 `asl::executor`，产出 `libasl.executor.so`）；`kotlin`（包 `com.github.asl.sys.executor`，`ExecutorRole` 经 UniFFI `com.github.asl.sys.executor.bindings` 与 `LibBinderNdk` 暴露 `IExecutor` 端点，零 `runtime/*` 兄弟依赖） |
| `runtime/engine/` | Go、Kotlin | 可选容器引擎域：`go`（`package engine`，dockerd/containerd/BuildKit 与扁平网桥，`libasl.engine.so`，零 gVisor 内核/`libbinder_ndk`/`libc++_shared.so` 依赖）与 `kotlin`（拆出纯薄 `:api` `EngineControl` 供 `app/base` 并行编译；主目标 `:engine` 实现 `EngineRole`，消费 `framework/container/kotlin:{driver,control}`，零 `runtime/*` 兄弟依赖） |
| `runtime/display/` | Kotlin、Rust + C++ | 可选宿主显示域：服务端 `{kotlin,rust}/server`（`DisplayRole`、虚拟 DRM/KMS、`ImportedAhbStore`、3D AHB 导出、`evdev`、`AgentBridge`、多线程 Kumquat GPU、Tier 1/2 呈现，`libgfxstream_backend.so` + `libasl.display.so`）；客户端 `{kotlin,rust}/client`（`DisplayActivity`、`DisplayClient` 与原生输入/IME 引擎 `libasl.display.client.so`） |
| `runtime/audio/` | Kotlin、Rust、Assets | 可选宿主音频域：`rust` 组合 `//bindings/{pulseaudio,oboe}` 产出 `libasl.audio.so`（回放 `asl_output` + 采集 `asl_input`）；`kotlin` 注册按需顶层单例 `AudioRole` 与 `microphone` FGS；`assets` 提供音频第三方许可证资产 |
| `runtime/codec/` | Kotlin、Rust | 可选宿主硬件视频编解码域：`rust` 组合 `//framework/{dbus,media,ndk}` 与 `//bindings/libyuv` 产出 `libasl.codec.so`（`dev.asl.Codec1` 异步解码服务、纯 Rust NDK `AMediaCodec` 编码器与持久 AHB 池）；`kotlin` 承载 Java `VideoDecoderHost` 与按需单例 `CodecRole` |
| `runtime/camera/` | Kotlin、Rust | 可选宿主摄像头域：`rust` 组合 `//framework/{dbus,media,ndk}` 与 `//bindings/libyuv` 产出 `libasl.camera.so`（`dev.asl.Camera1`、CPU `memfd` + 硬件 AHB 零拷贝与多路扇出）；`kotlin`（`enable_hilt=False` 保留 CameraX 1.7.0 原生库）注册按需单例 `CameraRole` 与 `camera` FGS |
| `runtime/bluetooth/` | Kotlin、Rust | 可选宿主蓝牙域：`rust` 组合 `//bindings/bluez/rust` 与 `//framework/dbus` 产出 `libasl.bluetooth.so`（`dev.asl.Bluetooth1`、MGMT 1.19、BlueZ ATT/GATT、SDP、BLE AD 与流中继）；`kotlin` 基于公开 Android SDK 与 Nordic BLE 注册按需单例 `BluetoothRole` |
| `runtime/tpm/` | Kotlin、Rust | 可选宿主软件 TPM 2.0 域（`split_tpm`）：`rust` 组合 `//framework/dbus` 与 `//bindings/libtpms` 产出 `libasl.tpm.so`（`dev.asl.Tpm1`）；`kotlin` 持有 `TpmArguments`、注册具名子角色 `TpmRole`、`EncryptedTpmStateStore`（`KeyStoreEnvelope`）与 `TpmDriver`（`ContainerDriver` SPI，承载容器启动与销毁清理） |
| `runtime/inference/` | Kotlin、Rust | 可选宿主硬件加速推理域：`kotlin/api`（打入 `base.apk`）定义厂商后端 `InferenceBackendProvider` SPI 与通用 `VendorBackendSupport`；`kotlin/core`（`split_inference`）注册按需共享单例 `InferenceRole` 与 `InferenceDriver`；`kotlin/qnn`（`split_inference_qnn`，`include_in_monolithic = False`）提供高通 QNN HTP 厂商 SPI 实现；`kotlin/neuropilot`（`split_inference_neuropilot`，`include_in_monolithic = False`）提供联发科 NeuroPilot 厂商 SPI 实现；`rust` 产出 `libasl.inference.so`，动态加载 `//bindings/onnxruntime`（`libonnxruntime.so`）暴露 KServe v2 gRPC、插件 EP 首次探针/EPContext 缓存与通用 `dev.asl.Shm1` 零拷贝 `/dev/shm` |
| `guest/{audio,codec,glibc,graphics,inference,init,xta64}/` | Rust、C/C++、Assets | 打包为原始无压缩 16 KiB `//guest:core_erofs`（`assets/core.erofs`，聚合 `opt/{glibc,init,xta64}`）与独立 `//guest/{audio,codec,graphics,inference}:{audio,codec,display,inference}_erofs`（`assets/features/{audio,codec,display,inference}.erofs`，均 `ZIP_STORED` 直存 APK/Split）的 7 项客体只读载荷：`audio`（ALSA/PipeWire 配置）、`codec/vaapi`（`libasl.codec.vaapi.so`，含 `asl_drv_video.so` 符号链接）、`glibc`（Debian ARM64 运行库）、`graphics`（`libasl.graphics.{egl,gbm,vulkan}.so`、Mesa Zink、MobileGlues、`asl-guest-agent`、`asl-desktop-session`）、`inference`（面向容器内 LLM 代理与开发者的 KServe v2 上下文指南 `README.md`）、`init`（静态 `tini`）、`xta64`（`linux/` Box64/Box32 `boot` 与 `wine/` 原生 ARM64 Wine ARM64EC `asl.xtajit64.dll` / WoW64 `asl.xtajit.dll`） |
| `bazel/`、`tools/`、`tests/` | Starlark、Python、Kotlin、Go、Rust、JS | 通用构建规则、工具链与质量门（`bazel/`）；离线代码生成、打包器与 IDE 桥接（`tools/{abi-codegen,apk-packer,bridge-common,erofs-packer,gobind/{go,kotlin},goexport,golangci-driver,gradle-bridge,hilt-bridge,hosted-abi,ksp2-bridge,lint-bridge,rust-build-support,stateify,ts-proto,uniffi-bindgen,webview-compat,xta64-bindings}`）；独立测试、基准与真机编排套件（`tests/{bench,device,devtools,gobind,graphics,guest-erofs,hilt,hosted,interop,ntsync,split-smoke,upstream}`），不进入产品 |
| `3rdparty/` | — | 9 个只读子模块（均为组织 fork，工作分支 `rosetta`），见[第三方依赖](../development/third-party.md) |

受 Go `c-shared` 单进程单运行时约束，每个 Employee 进程终生只承载单一角色；各 Go 角色经 `//bazel/rules:gobind.bzl`（`gobind_extract` / `gobind_native_library` 与 `gobind_kotlin_codegen` / `gobind_android_library`）与 `tools/gobind/{go,kotlin}` 分别编为纯 C ABI 的独立 `.so`（`libasl.engine.so` 与 `libasl.sentry.so`，各自导出至 `com.github.asl.sys.engine.gobind` 与 `com.github.asl.sys.sentry.gobind`），并共用全 APK 唯一的 `//framework/gobind/kotlin` 纯 Kotlin JNA 运行时（各模块 `GobindModule` 首次调用时惰性触发 `GoRuntime.load("<lib>", this)`，不依赖 Android `Context`）。原生库在对应角色初始化时按需加载，模块依赖不触发 Go/Rust 初始化。生产 Android/Kotlin 代码的后台串行与并发调度统一收口于 `QueuedWork` 与 Kotlin `Dispatchers.IO`（Android Lint 自定义策略检查 `KotlinPolicyDetector` 通过 `ForbiddenImport` 禁止私建 `HandlerThread` 或 `Executors` 线程池）。

---

## Kotlin 的分层

| 层 | 内容 |
|---|---|
| 通用框架与契约层（`framework/{foundation/kotlin,container/kotlin,binder,hilt,process,startup}`、`contracts/parcel/*`） | 承载通用 Android / JVM 基础底座（`com.github.asl.foundation` 的 `.split` 双路 `ApkServiceLoader`/`SplitServiceCache`/`FeatureNotInstalledException`/`SplitComponentFactory`/`ActivityOverride`、`.os` `BaseContentProvider`/`DeviceSocInfo`/`KeyStoreEnvelope`/`LibAndroid`/`LibBinderNdk`/`RuntimePermission`/`RuntimePermissionRegistry`/`QueuedWork`/`DefaultScheduledExecutor`/`SystemCleaner`/`ProcessContext`、`.io` `IoUtils`/`ProxyAssetFds`/`ErofsArchive`/`ZstdTarExtractor`/`ZstdBundle`/`ZstdBundles` 与共享内存 NIO 通道及 `.uds` Rust AF_UNIX Socket）、容器业务框架（`com.github.asl.container` 的 `:driver` `ContainerDriver`/`DriverPlan`/`ContainerDriverRegistry`/`HostFontImage`/`HostFontImageRegistry` 与 `:control` `SentryControl`/`ExecSessionControl`/`ExecSessionWatcher`）、`framework/hilt` 跨 Split 全组件 Hilt 桥接运行时、3 套中立 Parcel 契约、`@BinderService` 协程 Binder RPC 框架、基于 `LifecycleService` 的 `BossService`/`EmployeeService`、`BossFgsController`、进程树、Room 存储、SPI 注册表与 `StartupEngine` |
| 扩展点 | `Role`/`RoleFactory`（经密封 `RoleLaunchPolicy` 支持 `OnDemand`/`Persistent`/`SharedSingleton`），标注 `@AutoService` 并由 `ApkServiceLoader` 发现、经进程级懒初始化单例 `RoleFactoryRegistry.shared` 访问 |
| 子系统角色层（`runtime/{sentry,executor,engine,audio,bluetooth,camera,codec,inference,tpm}/kotlin` 与 `runtime/display/kotlin/server`） | 10 类角色（`SentryRole`、`ExecutorRole`、`EngineRole`、`AudioRole`、`BluetoothRole`、`CameraRole`、`CodecRole`、`DisplayRole`、`InferenceRole`、`TpmRole`）及各自 `@BinderService` 接口；全部 10 个 `runtime/*` 域彼此零依赖、统一消费 `framework/container/kotlin`，`runtime/engine/kotlin:api` 独立暴露 `EngineControl` 供 `app/base` 并行编译；前台客户端 `runtime/display/kotlin/client` 独立于服务端模块 |
| 记录层（`framework/process/runtime`） | Boss 的 `EmployeeStore`/`EmployeeDao` 保存公共出生快照与 Employee 父子关系；框架不强制 Role 依赖 `BossDatabase` |

角色专用实现放在角色类内，`EmployeeService` 只处理共同宿主逻辑，见[角色、进程树与管理链](../subsystems/process/architecture.md)。

---

## Go 的主要位置（单根 `go.mod` Monorepo）

全仓 Go 包统一归属仓库根 `go.mod`（`module github.com/Android-Subsystem-for-Linux/rosetta`，importpath 与仓库目录 1:1 映射；仅 `tools/stateify/go.mod` 独立隔离以避免与本地 gVisor fork 冲突）：

| 路径 | 内容 |
|---|---|
| `contracts/proto`（`:hosted_go`、`:gobind_ir_go`） | 跨语言 Go Protobuf 生成包（`contracts/proto/asl/hosted` 与 `contracts/proto/gobind`），见[原生绑定边界](../subsystems/ipc/native-bindings.md#protobuf-与二进制-abi-契约) |
| `contracts/abi/go/{hosted,netring}` | 跨组件共享内存协议与虚拟网卡环的 Go ABI 单源定义 |
| `framework/decorfs` | 零 gVisor 依赖的中立宿主存储与元数据引擎（`Host`/`HostFile`、256 桶锁、`AFS2`/`AFM2`、`l2s`、`Scrub` 与 `internal/statx`），见 [decorfs](../subsystems/decorfs/overview.md) |
| `framework/foundation/go/logcat`（含 `stdioinit`） | Go 侧写 Android `liblog` 日志缓冲的唯一包装（Sentry 的 gVisor 日志与 engine 的 dockerd 日志）；`stdioinit` 经 `init_deps` 仅注入 Android 业务 `c-shared` 库，将 stdout/stderr 与标准 `log` 重定向至 `GoLog` |
| `framework/foundation/go/proctitle` | 修改宿主 Linux 进程显示名（写 `/proc/self/task/<pid>/comm` 与栈上 `argv` 区），见[Linux 进程显示名](../subsystems/process/architecture.md#linux-进程显示名) |
| `framework/gobind/go` | `package gobindrt`：Go ↔ Kotlin 纯 C ABI 绑定运行时（`sync.Pool` 帧池、`binary.NativeEndian` 编解码与句柄/取消/回调表） |
| `framework/netstack/{netring,gateway}` | `netring` 跨进程共享内存虚拟网卡环与 `gateway` 容器 NAT 网关、UDP 批处理、DNS 与发布端口，见[容器网络](../subsystems/kernel/network.md) |
| `framework/container/go/mountspec` | 容器 `/mnt/asl` 挂载路径纯常量与 `SourcePath`（零依赖、零 `embedsrcs`），供 `engine` 与 `sentry` 共用 |
| `runtime/engine/go` | 容器引擎角色（`libasl.engine.so`）：进程内 dockerd、snapshotter、differ、task 运行时、`Start`、`dev.asl.*` 能力装配、`internal/layer` 解层与 `internal/network` 扁平网桥，见[容器引擎](../subsystems/engine/overview.md) |
| `runtime/sentry/go/pkg/roles/sentry` | Sentry 角色与 `Boot` 导出入口（`libasl.sentry.so`），见[原生绑定边界](../subsystems/ipc/native-bindings.md) |
| `runtime/sentry/go/pkg/sentry/boot` | 容器启动装配、挂载表、图形/编解码环境变量、网络初始化（含 `hostinet` 适配）与 checkpoint/restore，见[内核能力](../subsystems/kernel/capabilities.md) |
| `runtime/sentry/go/pkg/sentry/platform/asl` | 树外原生 `platform/asl` 执行平台、共享协议区与空闲 executor 复用池，见 [asl 执行平台](../subsystems/kernel/asl-platform.md) |
| `runtime/sentry/go/pkg/sentry/extensions/` | 树外虚拟设备与加载扩展：`binfmt`、`bluetooth`、`ntsync`、`shim`、`v4l2`、`vinput`、`virtgpu`、`vtpm`、`xta64` 及公共 `internal/hostdev`（含 `DialP2pDbus`、`SeqpacketClient`、`uevent`、`AhbBroker`） |
| `runtime/sentry/go/pkg/sentry/fsimpl/decorfs` | 基于 `framework/decorfs` 的薄 gVisor VFS 适配层（`Exclusive`/`Shared` 缓存与 save/restore），见 [decorfs](../subsystems/decorfs/internals.md#原生-vfs-实现与-exclusive-缓存) |
| `runtime/sentry/go/pkg/sentry/fsimpl/hostfonts` | 薄只读、零常驻 FD、零拷贝 `mmap` 的单挂载系统字体 VFS（接收 NDK `<android/system_fonts.h>` 枚举结果并挂载于 `/mnt/asl/opt/fonts/system`），见[运行期资产](../subsystems/kernel/assets-and-rootfs.md#系统与宿主字体只读共享) |
| `runtime/sentry/go/pkg/hosted/{bytestream,files,host,proxy}` | 共享字节流、映射 FD 关联、NDK Binder 控制与地址空间代理，见[Executor 通道与映射文件](../subsystems/ipc/executor-channel.md) |
| `runtime/sentry/go/assets` | 多 EROFS `Resources`/`ResourceManager`（无条件委托 `proxy.AssetFiles`）与内存后端 `MemoryResources`（`NewMemory`，零 `guest/` 依赖与零 `embedsrcs`）；交付 `core.erofs` 与 `features/{display,codec,audio,inference}.erofs` FD，Sentry 在 `/mnt/asl` `0555` `tmpfs` 骨架上经上游 `fsimpl/erofs` 只读懒挂载，见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) |

---

## KSP 的职责

```mermaid
flowchart TB
    Annotation["@EmployeeProcess(count=512, name=employee)"] --> Processor["KSP2 Service 生成器"]
    Processor --> Classes["EmployeeServiceGroup<br/>Process0…511"]
    Processor --> Index["Count / of(index)<br/>零反射组件索引"]
    Processor --> Manifest["非导出 Service 清单<br/>:employee0…511"]
```

注解只有 `count` 和 `name`，生成普通 Service 子类、进程名、零反射索引和非导出 manifest 条目（通过 `//tools/ksp2-bridge` 在 Bazel 沙箱内确定性输出）。统一组件池上限 512，所有角色共用，不预启动进程。角色注册（AutoService/ServiceLoader）与构建边界见[角色、进程树与管理链](../subsystems/process/architecture.md)。
