# 模块职责与 KSP

[文档目录](../README.md) · [总体架构](overview.md) · [构建](../development/building.md) · [术语表](../guide/glossary.md)

**App 是框架的调用方。核心运行时与执行端提供通用机制，不依赖 App 的业务代码、资源或示例配置；调用方更换 rootfs 或普通程序时，不需要修改框架。** 仓库采用按职责划分的顶层布局（`android/`、`contracts/`、`runtime/`、`guest/`、`host/`、`bazel/`、`tools/`、`tests/`、`3rdparty/`），依赖方向与构建边界见[职责边界](../../AGENTS.md#框架与应用的职责边界)和[构建](../development/building.md)。

```mermaid
flowchart TB
    App["android/app · UI / 业务调用方（@HiltAndroidApp / DataStore）"] --> Core
    App --> DevTools["android/devtools · :supervisor 进程 / runsc 会话"]
    App --> Startup["android/startup · 并发启动 DAG 框架<br/>annotations / core / hilt / ksp"]
    App -.可选.-> Audio["android/sys/audio + runtime/audio<br/>常驻 AudioRole / PulseAudio 17.0 / Oboe"]
    App -.可选.-> Display["android/sys/display + runtime/display + guest/graphics<br/>按容器 DisplayRole / 原生 Wayland Server / 16KB gfxstream / VSYNC"]
    DevTools --> Core
    subgraph Core["android/sys/core + runtime/sentry + runtime/shim"]
        K["Kotlin/AIDL<br/>EngineRole / SentryRole / ExecutorRole"]
        G["runtime/sentry（Go）<br/>gVisor / sentry / decorfs / engine · libgojni.so"]
        S["runtime/shim（Rust）<br/>executor DBT · libshim.so"]
        K -->|"gobind-bazel"| G
        K -->|"UniFFI"| S
    end
    K --> Worker["android/worker/runtime · 通用多进程 Worker 框架<br/>Supervisor / WorkerService / Role / Hilt DI + SPI"]
    Audio --> Worker
    Display --> Worker
    Worker --> Startup
    S --- X["guest/xta64（Rust + Box64）<br/>x64 兼容层"]
    Proto["contracts/proto"] --> JVM["android/proto · JVM PB / gRPC"]
    JVM --> K
    Proto --> GoPB["Go PB / gRPC（输出树）"]
    GoPB --> G
    Proto --> HostCLI["host/devtools · QuickJS + TS Fat APE"]
    KSP["android/worker/{annotations,ksp}<br/>512 个 Service + 索引 + manifest"] --> Worker
```

## 仓库目录与顶层模块

### Android / JVM 工作区（`android/`）

| 模块 | 语言 | 职责 |
|---|---|---|
| `android/app` | Kotlin（Compose / Hilt） | 应用界面与业务流程：`@HiltAndroidApp` 入口与 `@AndroidEntryPoint` 界面（`MainActivity`、`DisplayActivity`），全部原生 UI 基于 Jetpack Compose 与 `RosettaTheme`，持久化设置统一经 Jetpack DataStore（`AppPreferences`、`DisplayPreferences`）；通过 `//bazel/bundle:android` 消费 `guest/arcane` 构建的 `ui-image.{tar,json}`，经 `DashboardStartupTasks` 声明式编译期 DAG 在主界面进程启动期并行预热 `GeckoRuntime` / `WebExtension` / `DashboardBrowser` 与 `ISupervisor` / `IEngine` / `rosetta-ui` 容器并附着到 Compose `AndroidView(GeckoView)`，接入 `androidx.profileinstaller` 与 Baseline/Startup Profile 优化多进程冷启动；核心框架不感知 Arcane |
| `android/baselineprofile` | Kotlin（Macrobenchmark） | 基于 `com.android.test` 与 `androidx.baselineprofile` 的 Baseline/Startup Profile 生成器与冷启动基准模块（`BaselineProfileGenerator`、`StartupBenchmarks`），产物落盘至 `android/app/src/main/generated/baselineProfiles/` 供 release 构建打包进 `assets/dexopt/baseline.prof` 并驱动 D8/R8 主 DEX 布局优化 |
| `android/startup/{annotations,core,hilt,ksp}` | Kotlin | 内部并发启动 DAG 框架（`com.github.rosetta.startup`）：提供 `@Task`/`@Trigger` 注解、单飞缓存与反死锁并发引擎 `StartupEngine`（支持 `invalidate()` 传递失效与关键路径诊断）、Hilt `@Singleton` 多重绑定集成以及 KSP 编译期 Hilt Module 生成，按进程精确路由（主进程与 `:supervisor` 各自触发，`:worker*`/Gecko 子进程零启动任务） |
| `android/worker/{annotations,ksp,runtime}` | Kotlin/AIDL | 内部通用多进程 Worker 框架（`com.github.rosetta.worker`）：`:worker:annotations` + `:worker:ksp` 生成 512 个 Worker Service 子类、零反射索引与 manifest；`:worker:runtime` 承载 `SupervisorService`（`@AndroidEntryPoint` + `:supervisor` 启动任务）、`WorkerService`（经 `WorkerEntryPoint` 接入 Hilt）、`WorkerManager`、`WorkerTree`、`WorkerStore`、`SupervisorDatabase`、`SupervisorAssetFiles`、`RoleFactoryRegistry`（Hilt `@Singleton` 注入，底层保留 `@AutoService` + `ApkServiceLoader` SPI 发现）、`IOUtils`、`QueuedWork`、`ComponentService`、`ServiceBinding`，以及 `Role`/`RoleFactory`/`WorkerEnvironment`、`ISupervisor`/`IWorker`/`IWorkerHost` 与对应 Parcel 契约 |
| `android/sys/core` | Kotlin/AIDL | 核心角色库（`com.github.rosetta.sys.core`，合并原 `:shim`）：保留经 AutoService 注册的 `EngineRole`、`SentryRole`、`ExecutorRole` 及其辅助类与专属 AIDL/Parcel，并从 `//bazel/bundle:android` 消费 `libgojni.so`、`libshim.so`、gobind/UniFFI 绑定及拍平的 `assets/mnt/{sysroot,docker,xta64}` |
| `android/sys/audio` | Kotlin | 可选的宿主全局音频角色模块（`com.github.rosetta.sys.audio`）：只依赖 `:worker:runtime`，注册常驻顶层 `AudioRole`（`RoleKey("audio")`），从 `//bazel/bundle:android` 消费 `runtime/audio` 的 5 个 16 KB 对齐原生库、UniFFI 绑定、`assets/mnt/audio/` 与 `assets/licenses/audio/` |
| `android/sys/display` | Kotlin | 可选的宿主显示角色模块（`com.github.rosetta.sys.display`）：只依赖 `:worker:runtime`，注册命名子角色 `DisplayRole`（`RoleKey("display")`），从 `//bazel/bundle:android` 消费 `runtime/display` 与 `guest/graphics` 的 16 KB 对齐宿主渲染库、UniFFI 绑定与 `assets/mnt/{display,graphics}/` |
| `android/devtools` | Kotlin | Android 侧 CLI 接入库：`DevToolsProvider` 运行在 `:supervisor` 进程（零 Hilt 耦合，复用唯一 FGS 避免 Cached App Freezer 冻结），经 `SupervisorConnector`、`RunscSession`、`RunscCommand`、`RunscFormatter`、`RunscStdio` 访问公开 AIDL，并将 `//host/devtools:devtools` Fat APE 打包为 APK 的 `assets/host/devtools` |
| `android/proto` | Protobuf / Kotlin | 生成 JVM/gRPC Kotlin 绑定（schema 指向 `contracts/proto/`） |
| `android/uds` | Kotlin | 基于 `LocalSocket` 的 AF_UNIX `Socket`/`ServerSocket` 与工厂，供 App 让 OkHttp 经 `docker.sock` 访问 Docker Engine API |
| `android/build-logic` | Kotlin（Gradle） | 极薄的 Gradle 约定插件（`build.android.*`、`build.hilt`、`build.jvm`、`build.bazel.toolchain`）、`BazelBundleTask` 桥接与启动页位图生成 |

### 原生、客体与工具工作区（Bazel）

| 目录 | 语言 | 职责 |
|---|---|---|
| `contracts/` | Protobuf、Rust | 跨语言单一契约：`contracts/proto/`（全部 Protobuf schema）与 `contracts/shim-abi/`（`/dev/shim` 执行接口） |
| `runtime/sentry/` | Go | gVisor 用户态内核接入、decorfs、Resources、hosted 接缝与[容器引擎](../engine/overview.md)；通过 `//tools/gobind-bazel` 产出唯一 `libgojni.so` |
| `runtime/shim/` | Rust | executor 内的 DBT 执行端（A64/x64 翻译、持久缓存、UniFFI 接口），产出 `libshim.so`，见 [shim 概览](../shim/overview.md) |
| `runtime/audio/` | Rust + C | 宿主嵌入式 PulseAudio 17.0（`libpulse`、`libpulsecommon-17.0`、`libpulsecore-17.0`、`libprotocol-native`）、`libsndfile 1.2.2`、`speexdsp 1.2.1`、Oboe 与 `librosetta_audio.so` |
| `runtime/display/` | Rust + C++ | 宿主纯 Rust 标准 Wayland Server、Kumquat GPU 服务、`AChoreographer` VSYNC 合成与 16 KB 对齐的 `libgfxstream_backend.so` / `librosetta_display.so` |
| `guest/graphics/` | Rust + C/C++ | Linux ARM64 客体标准图形栈（`libasl-egl.so`、`libasl-gbm.so`、`libasl-gles.so`、gfxstream 客体库与 `libmobileglues.so`），见 [winsys](../graphics/winsys.md) |
| `guest/xta64/` | Rust + Box64 C | x64 兼容层，Bazel 直接编排只读 `3rdparty/box64` 与 Rust 逻辑并经 `//tools/xta64-elf-patch` 产出 `boot`，见 [xta64](../x64/xta64.md) |
| `guest/arcane/` | Go + Node | 静态构建内置 `rosetta/ui` `linux/arm64` OCI 镜像（`ui-image.{tar,json}`） |
| `host/devtools/` | TypeScript + C++20 | 跨平台双架构（`x86_64` + `aarch64`）Fat APE 宿主命令行（QuickJS-NG + nghttp2），提供 `devtools runsc` 与 `devtools docker` |
| `bazel/` | Starlark + Python | 统一聚合包 `//bazel/bundle:android`、第三方覆盖定义（`bazel/overlays/`）、平台与工具链配置、`elf_audit_test`、`//bazel/lint:no_duplicate_deps` 与 `//bazel/lint:format` |
| `tools/`、`tests/` | Go、Rust、C、汇编 | 设备测试总控（`//tools/device`）、systrap 同步（`//tools/systrap-sync`）、代码生成器（`gobind-bazel`、`hosted-abi`、`stateify`、`uniffi-bindgen`、`xta64-*`）与基准/集成测试，不进入产品 |
| `3rdparty/` | — | 9 个只读子模块（组织 fork 与原版上游源码树），见[第三方依赖](../development/third-party.md) |

一个进程只能有一个 Go 运行时，所有导出的 Go 包在 `runtime/sentry` 里一次绑定成 `libgojni.so` 与 `com.github.rosetta.sys.core.gobind` 下的 Java 类。不为每个角色新建模块；原生库在对应角色初始化时加载，模块依赖不触发 Go/Rust 初始化。

## Kotlin 的分层

| 层 | 内容 |
|---|---|
| 通用框架层（`:worker:*`、`:startup:*`） | `:worker:runtime` 承载 `SupervisorService`、`WorkerService`、`WorkerManager`、`WorkerTree`、`WorkerStore`、`SupervisorDatabase`、`SupervisorAssetFiles`、`RoleFactoryRegistry`、`ApkServiceLoader`、`IOUtils`、`QueuedWork`、`ComponentService`、`ServiceBinding` 及 DI 绑定；`:startup:*` 承载声明式并发启动 DAG 引擎与 KSP Hilt 生成器 |
| 扩展点 | `Role`/`RoleFactory`（Worker 进程里的固定职责，支持常驻顶层与具名子 Worker），标注 `@AutoService` 并由 `ApkServiceLoader` 发现、经 Hilt 注入为 `@Singleton RoleFactoryRegistry` |
| 子系统角色层（`:sys:{core,audio,display}`） | `EngineRole`、`SentryRole`、`ExecutorRole`、`AudioRole`、`DisplayRole` 及对应辅助类与专属 AIDL/Parcel；Factory、Arguments 与 Binder 放在同名类内 |
| 记录层（`:worker:runtime`） | Supervisor 的 `WorkerStore`/`WorkerDao` 保存公共出生快照与 Worker 父子关系；框架不强制 Role 依赖 `SupervisorDatabase` |

角色专用实现放在角色类内，WorkerService 只处理共同的宿主逻辑，见[角色与 Factory](../workers/roles.md)与 [Worker 进程树](../workers/management.md#进程树)。

## Go 的主要位置（`runtime/sentry/`）

| 路径 | 内容 |
|---|---|
| `runtime/sentry/bind` | 只服务 gobind 绑定的导出，见 [Kotlin ↔ Go](../ipc/native-bindings.md) |
| `runtime/sentry/pkg/roles/sentry` | sentry 角色 |
| `runtime/sentry/pkg/engine` | 容器引擎：进程内的 dockerd、differ、task 运行时与 bridge 网络，见[容器引擎](../engine/overview.md) |
| `runtime/sentry/pkg/logcat` | Go 侧写 Android 日志缓冲的唯一包装：Sentry 的 gVisor 日志与 engine 的 dockerd 日志 |
| `runtime/sentry/pkg/sentry/fsimpl/decorfs` | [decorfs](../storage/decorfs/overview.md) |
| `runtime/sentry/pkg/sentry/gateway` | 容器 eth0 的 NAT 网关、DNS 与发布端口，见[容器网络](../runtime/network.md) |
| `runtime/sentry/pkg/hosted/{host,proxy,control}` | 宿主与地址空间代理，不识别 Worker 组件槽 |
| `runtime/sentry/pkg/hosted/files` | 映射 FD 关联，执行端对应 `runtime::files`，见[映射文件](../ipc/mapping-files.md) |
| `runtime/sentry/assets` | Resources/ResourceManager；Sentry 选择挂载点，decorfs 提供通用只读目录挂载，见[运行资源](../runtime/assets.md) |

## KSP 的职责

```mermaid
flowchart LR
    Annotation["@RosettaProcess(count=512, name=worker)"] --> Processor["Service 生成器"]
    Processor --> Classes["WorkerServiceGroup / Process0…511"]
    Processor --> Index["Count / of(index)<br/>零反射组件索引"]
    Processor --> Manifest["非导出 Service<br/>:worker0…511"]
```

注解只有 `count` 和 `name`，生成普通 Service 子类、进程名、零反射索引和非导出 manifest 条目。统一组件池上限 512，所有角色共用，不预启动进程。角色注册（AutoService/ServiceLoader）与构建边界见[角色与 Factory](../workers/roles.md)。
