# 模块职责与 KSP

[文档目录](../README.md) · [总体架构](overview.md) · [构建](../development/building.md) · [术语表](../guide/glossary.md)

**App 是框架的调用方。core 与执行端的运行时库提供通用机制，不依赖 App 的业务代码、资源或示例配置；调用方更换 rootfs 或普通程序时，不需要修改框架。** 依赖方向和审查要求见[职责边界](../../AGENTS.md#框架与应用的职责边界)，SDK 级别与工具链见[构建](../development/building.md)。

```mermaid
flowchart TB
    App["app · UI / 业务调用方"] --> Core
    App --> DevTools
    App -.可选.-> Audio["audiosys · Android 库 + Rust/PA<br/>常驻 AudioRole / 协程音频焦点 / Oboe"]
    App -.可选.-> Display["displaysys · Android 库 + Rust/gfxstream<br/>按容器 DisplayRole / Kumquat / VSYNC"]
    DevTools["devtools · Android 库 + 宿主 CLI<br/>DevToolsProvider / runsc 会话 / QuickJS + TS Fat APE"] --> Core
    subgraph Core["core · Android 库"]
        K["Kotlin/AIDL<br/>EngineRole / SentryRole / ExecutorRole"]
        G["Go<br/>gVisor / sentry / decorfs / engine"]
        K -->|"gomobile · 唯一 libgojni.so"| G
    end
    K --> Arch["arch · Android 库<br/>Supervisor / WorkerService / WorkerManager<br/>Role / QueuedWork / Worker AIDL"]
    Audio --> Arch
    Display --> Arch
    Display --> Winsys["winsys · Android 宿主渲染库<br/>libgfxstream_backend.so + 窗口桥"]
    K --> Shim["shim · Rust<br/>executor 执行端"]
    Shim --- X["xta64 · Rust + Box64<br/>x64 兼容层"]
    Proto["proto · 单源 schema"] --> JVM[":proto · JVM PB / gRPC 生成"]
    JVM --> K
    Proto --> GoPB["core/api · Go PB / gRPC 生成"]
    GoPB --> G
    Proto --> DevToolsPB["devtools · TS PB 生成"]
    DevToolsPB --> DevTools
    KSP["annotations / ksp<br/>Service 子类 + 索引 + manifest"] --> Arch
```

## 顶层模块

| 目录 | 语言 | 职责 |
|---|---|---|
| `app/` | Kotlin（Compose） | 应用界面与业务流程：全部原生 UI 基于 Jetpack Compose 与 `RosettaTheme`（含 `MainActivity` 启动骨架/状态胶囊/后台恢复遮罩/原生弹窗与 `DisplayActivity` 移动端远控界面）；内置 Arcane 容器镜像 `rosetta/ui`（由 `:app:buildArcaneImage` 从 `3rdparty/arcane` 构建）、通过 `ISupervisor`/`IEngine` 与 `docker.sock` 自动拉起名为 `rosetta-ui` 的容器（数据卷 `rosetta-ui-data`），并在全屏 GeckoView 中托管。网页桥是 APK 内置的 Gecko 扩展（`assets/bridge`），它的 content script 只在本机 Arcane 来源的主文档里提供 `window.rosettaBridge`，经原生端口完成[首屏交接](../design/splash-screen.md)、引擎配置与镜像源探测。GeckoRuntime 只在界面进程创建，Supervisor 与 Worker 进程不加载 Gecko；核心框架不感知 Arcane |
| `arch/` | Kotlin/AIDL | 通用进程架构层（`com.github.rosetta.arch`）：承载 `SupervisorService`、`WorkerService`（经 KSP 生成 512 组件池）、`WorkerManager`、`WorkerTree`、`WorkerStore`、`SupervisorDatabase`、`SupervisorAssetFiles`、`RoleFactoryRegistry`、`ApkServiceLoader`、`IOUtils`、`QueuedWork`、`ComponentService`、`ServiceBinding`，以及 `Role`/`RoleFactory`/`WorkerEnvironment`、`ISupervisor`/`IWorker`/`IWorkerHost` 与对应 Parcel 契约；形成 Worker → Role 两层结构，让外挂可选角色模块（如 `audiosys`）只依赖 `:arch`、不依赖 `:core` |
| `audiosys/` | Rust + Kotlin | 可选的宿主全局音频角色模块（`com.github.rosetta.audiosys`）：只依赖 `:arch`，通过 `RoleFactory` SPI 注册常驻顶层 `AudioRole`（`RoleKey("audio")`），在独立进程中托管全局唯一 PulseAudio v17.0 与 `oboe-rs`/Oboe 输出，经 UniFFI 挂起接口与协程在 `QueuedWork`/`Dispatchers.IO` 维护单一 Android 音频焦点与固定端点 `<filesDir>/audio/pulse/native`，并将 ALSA/PipeWire 配置模板打包进 `assets/mnt/files/audio/` |
| `displaysys/` | Rust + Kotlin | 可选的宿主显示角色模块（`com.github.rosetta.displaysys`）：只依赖 `:arch` 与 `:winsys` 的 `androidRendererOutput` 产物，通过 `RoleFactory` SPI 注册命名子角色 `DisplayRole`（`RoleKey("display")`，参数 `StringArgument`）。每个开启 `dev.rosetta.display=true` 的容器由其 `SentryRole` 派生名为 `display:<containerId>` 的独立进程，运行硬件 GLES ≥ 3.2 探测、嵌入式 Kumquat GPU 服务、宿主 `memfd` 2D 池、`AChoreographer` VSYNC 合成呈现与非阻塞 `input_event` 转发 |
| `uds/` | Kotlin | Android 库：基于 `LocalSocket` 的 AF_UNIX `java.net.Socket`/`ServerSocket` 与对应工厂。`UnixSocketFactory` 把 transport 给的 TCP 地址换成构造时指定的 socket，App 借它让 OkHttp 经 `docker.sock` 调用 Docker Engine API |
| `core/` | Go + Kotlin/AIDL | 一个 Android 库，Kotlin 全部在 `com.github.rosetta.core` 包（依赖 `:arch`）。Kotlin 侧只保留经 AutoService 注册的 Role 实现（`EngineRole`、`SentryRole`、`ExecutorRole`）及其辅助类与专属 AIDL/Parcel；Go 侧是 gVisor 接入、decorfs、Resources、hosted 接缝与[容器引擎](../engine/overview.md) |
| `devtools/` | TypeScript + C++20 + Kotlin | Android 库与宿主命令行工具：`DevToolsProvider`（App 主进程）与 runsc 会话实现 CLI 接入；QuickJS-NG 执行 TypeScript 业务逻辑，C++ 只保留运行时、socket 原语与 nghttp2/命名管道绑定；编译为单一跨平台（x86_64 + aarch64）Fat APE，提供 `devtools runsc`（见 [runsc 接入](../ipc/runsc-grpc.md)）与 `devtools docker`（见[容器引擎](../engine/overview.md#docker-api)），并由 `:devtools:stageHostAssets` 打包进 APK `assets/host/devtools` |
| `annotations/`、`ksp/` | Kotlin | 生成 Worker Service 子类、进程名、组件索引和 manifest 条目 |
| `shim/` | Rust | executor 内的执行端，见 [shim 概览](../shim/overview.md) |
| `xta64/` | Rust + Box64 C | x64 兼容层，与 shim 同属根 Cargo workspace；Box64 源码仍由 Box64 的 CMakeLists 构建，`:xta64` 把加载器、配置与许可证交给 core 的运行资源，公共 glibc 闭包由 `:sysroot` 提供，见 [xta64](../x64/xta64.md) |
| `sysroot/` | Gradle 声明 | 公共 AArch64 运行期 sysroot（只有库，不含头文件）：一份固定 Debian glibc、动态加载器与 libgcc，连同许可证与摘要交给 core 的运行资源，guest 中位于 `/mnt/asl/sysroot/` |
| `proto/` | Protobuf | 唯一 schema；`:proto` 生成 JVM 代码，`core/api` 生成 Go 代码，`:devtools` 生成 TypeScript 代码，见 [Protobuf 生成](../development/protobuf.md) |
| `winsys/` | Rust + C/C++ | Linux 纯 Wayland 客体窗口库与 Android 宿主渲染库（含树外 Android 窗口与合成桥接，经 Gradle `androidRendererOutput` 向 `:displaysys` 导出），见 [winsys](../graphics/winsys.md) |
| `toolchains/` | Kotlin（Gradle） | 约定插件与任务类型：每类构建（Go、Cargo、CMake、pnpm、vcpkg、cosmocc/APE、clang-format、资源打包）只有一份实现，见[构建](../development/building.md#构建脚本的组织) |
| `cmake/vcpkg/` | CMake | 仓库统一的 vcpkg triplets（`x64-cosmo`、`arm64-cosmo`、`arm64-android-api26`）、工具链与 overlay ports（`pulseaudio`、`quickjs-ng`），服务未 fork 的 C/C++ 依赖 |
| `3rdparty/` | — | 打过补丁的 fork 与非库源码树子模块，见[第三方依赖](../development/third-party.md) |
| `tools/`、`tests/` | Go、C、汇编 | 开发与设备测试工具（`./gradlew device` 的实现、生成器、lint 版本固定）和测试输入，不进入产品 |

依赖只沿一个方向：

```mermaid
flowchart LR
    App[":app"] --> Core[":core"]
    App --> Uds[":uds"]
    App -.可选.-> Audio[":audiosys"]
    App -.可选.-> Display[":displaysys"]
    Audio --> Arch[":arch"]
    Display --> Arch
    Display --> Winsys[":winsys"]
    Core --> Arch
    Core --> Proto[":proto"]
    Core --> Shim[":shim"]
    Core --> Sysroot[":sysroot payload"]
    Core --> Xta64[":xta64 payload"]
    Core --> DevTools[":devtools payload"]
    Arch -.KSP.-> Ksp[":ksp / :annotations"]
    Shim --> Abi["shim/abi<br/>/dev/shim 契约"]
    Xta64 --> Abi
    Core & Audio & Display & Shim & Xta64 & Winsys --> Third["3rdparty 子模块"]
```

一个进程只能有一个 Go 运行时，所有导出的 Go 包在 core 里一次绑定成 `libgojni.so` 与 `com.github.rosetta.core.gobind` 下的 Java 类。不为每个角色新建模块；原生库在对应角色初始化时加载，模块依赖不触发 Go/Rust 初始化。

## Kotlin 的分层

| 层 | 内容 |
|---|---|
| 架构层（`:arch`） | `SupervisorService`、`WorkerService`、`WorkerManager`、`WorkerTree`、`WorkerStore`、`SupervisorDatabase`、`SupervisorAssetFiles`、`RoleFactoryRegistry`、`ApkServiceLoader`、`IOUtils`、`QueuedWork`、`ComponentService`、`ServiceBinding`，以及 `Role`/`RoleFactory`/`WorkerEnvironment`、`ISupervisor`/`IWorker`/`IWorkerHost` 与对应 Parcel 契约 |
| 扩展点 | `Role`/`RoleFactory`（Worker 进程里的固定职责，支持常驻顶层与具名子 Worker），标注 `@AutoService` 并由 `ApkServiceLoader` 发现 |
| 角色层（`:core`） | `EngineRole`、`SentryRole`、`ExecutorRole` 及对应辅助类与专属 AIDL/Parcel；Factory、Arguments 与 Binder 放在同名类内 |
| 记录层（`:arch`） | Supervisor 的 `WorkerStore`/`WorkerDao` 保存公共出生快照与 Worker 父子关系；框架不强制 Role 依赖 `SupervisorDatabase` |

角色专用实现放在角色类内，WorkerService 只处理共同的宿主逻辑，见[角色与 Factory](../workers/roles.md)与 [Worker 进程树](../workers/management.md#进程树)。

## Go 的主要位置

| 路径 | 内容 |
|---|---|
| `core/bind` | 只服务 gomobile 绑定的导出，见 [Kotlin ↔ Go](../ipc/native-bindings.md) |
| `core/pkg/roles/sentry` | sentry 角色 |
| `core/pkg/engine` | 容器引擎：进程内的 dockerd、differ、task 运行时与 bridge 网络，见[容器引擎](../engine/overview.md) |
| `core/pkg/logcat` | Go 侧写 Android 日志缓冲的唯一包装：Sentry 的 gVisor 日志与 engine 的 dockerd 日志 |
| `core/pkg/sentry/fsimpl/decorfs` | [decorfs](../storage/decorfs/overview.md) |
| `core/pkg/sentry/gateway` | 容器 eth0 的 NAT 网关、DNS 与发布端口，见[容器网络](../runtime/network.md) |
| `core/pkg/hosted/{host,proxy,control}` | 宿主与地址空间代理，不识别 Worker 组件槽 |
| `core/pkg/hosted/files` | 映射 FD 关联，执行端对应 `runtime::files`，见[映射文件](../ipc/mapping-files.md) |
| `core/assets` | Resources/ResourceManager；Sentry 选择挂载点，decorfs 提供通用只读目录挂载，见[运行资源](../runtime/assets.md) |

## KSP 的职责

```mermaid
flowchart LR
    Annotation["@RosettaProcess(count=512, name=worker)"] --> Processor["Service 生成器"]
    Processor --> Classes["WorkerServiceGroup / Process0…511"]
    Processor --> Index["Count / of(index)<br/>零反射组件索引"]
    Processor --> Manifest["非导出 Service<br/>:worker0…511"]
```

注解只有 count 和 name，生成普通 Service 子类、进程名、零反射索引和非导出 manifest 条目。统一组件池上限 512，所有角色共用，不预启动进程。角色注册（AutoService/ServiceLoader）与构建边界见[角色与 Factory](../workers/roles.md)。
