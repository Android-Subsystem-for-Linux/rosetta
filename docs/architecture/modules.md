# 模块职责与 KSP

[文档目录](../README.md) · [总体架构](overview.md) · [构建](../development/building.md) · [术语表](../guide/glossary.md)

**App 是框架的调用方。核心运行时与执行端提供通用机制，不依赖 App 的业务代码、资源或示例配置；调用方更换 rootfs 或普通程序时，不需要修改框架。** 仓库采用按业务域内聚的顶层布局（`app/`、`framework/`、`contracts/`、`runtime/`、`guest/`、`devtools/`、`bazel/`、`tools/`、`tests/`、`3rdparty/`），依赖方向由 Bazel `visibility` 强制守护，边界见[职责边界](../../AGENTS.md#框架与应用的职责边界)和[构建](../development/building.md)。

```mermaid
flowchart TB
    App["app/ · UI / 业务调用方<br/>@HiltAndroidApp · Compose · DataStore"] --> Core
    App --> DevTools["devtools/android<br/>DevToolsProvider（:supervisor）"]
    App --> Startup["framework/startup<br/>并发启动 DAG 框架"]
    App -. "可选" .-> Audio["runtime/audio/{android,native}<br/>AudioRole · PulseAudio 17.0 · Oboe"]
    App -. "可选" .-> Display["runtime/display + guest/graphics<br/>DisplayRole · Wayland · Kumquat · 硬解"]
    DevTools --> Core
    subgraph Core["runtime/core/{android,sentry,shim}"]
        K["runtime/core/android（Kotlin/AIDL）<br/>EngineRole · SentryRole · ExecutorRole"]
        G["runtime/core/sentry（Go）<br/>Sentry · decorfs · engine · libgojni.so"]
        S["runtime/core/shim（Rust）<br/>executor DBT · libshim.so"]
        K -->|"gobind-bazel"| G
        G -->|"NDK Binder"| S
        K -->|"JNA 构造 NDK Binder"| S
    end
    K --> Worker["framework/worker/runtime<br/>Supervisor · WorkerService · Role SPI"]
    Audio --> Worker
    Display --> Worker
    Worker --> Startup
    S --- X["guest/xta64（Rust + Box64）<br/>x64 兼容层"]
    Proto["contracts/proto<br/>单一 Protobuf 契约源"] --> JVM["JVM PB / gRPC"] & GoPB["Go PB / gRPC"] & HostCLI["devtools/cli<br/>Cosmo Python Fat APE"]
    JVM --> K
    GoPB --> G
    KSP["framework/worker/{annotations,ksp}<br/>512 个 Service + 索引 + manifest"] --> Worker
```

## 仓库目录与顶层模块

### 应用与框架层

| 目录 | 语言 | 职责 |
|---|---|---|
| `app/` | Kotlin（Compose / Hilt） | 应用界面与业务流程：`@HiltAndroidApp` 入口与 `@AndroidEntryPoint` 界面（`MainActivity`、`DisplayActivity`），全部原生 UI 基于 Jetpack Compose 与 `RosettaTheme`，持久化设置统一经 Jetpack DataStore（`AppPreferences`、`DisplayPreferences`）；打包阶段汇入 `guest/arcane` 构建的 `ui-image.{tar,json}` 与各子系统资产/原生库，经 `DashboardStartupTasks` 声明式编译期 DAG 在主界面进程启动期并行预热 `DashboardBrowser`（系统 WebView + `androidx.webkit` 三级能力适配至 API 29）与 `ISupervisor` / `IEngine` / `rosetta-ui` 容器并附着到 Compose `AndroidView(FrameLayout)`，接入 `androidx.profileinstaller` 与 `app/profiles/` 中的 Baseline/Startup Profile；核心框架不感知 Arcane |
| `app/benchmark/` | Kotlin（Macrobenchmark） | Baseline/Startup Profile 生成器与冷启动基准模块（`BaselineProfileGenerator`、`StartupBenchmarks`），产出 `app/profiles/baseline-prof.txt` 与 `startup-prof.txt` 供 Release 构建经 R8 与 `profgen` 打包进 `assets/dexopt/baseline.prof{,m}` |
| `framework/startup/{annotations,core,hilt,ksp}` | Kotlin | 内部并发启动 DAG 框架（`com.github.rosetta.startup`）：提供 `@Task`/`@Trigger` 注解、单飞缓存与反死锁并发引擎 `StartupEngine`（支持 `invalidate()` 传递失效与关键路径诊断）、Hilt `@Singleton` 多重绑定集成以及 KSP 编译期 Hilt Module 生成，按进程精确路由（主进程与 `:supervisor` 各自触发，`:worker*` 进程零启动任务） |
| `framework/worker/{annotations,ksp,runtime}` | Kotlin/AIDL | 内部通用多进程 Worker 框架（`com.github.rosetta.worker`）：`annotations` + `ksp` 生成 512 个 Worker Service 子类、零反射索引、manifest，以及 `@AsyncBinder` AIDL 的客户端同名 `suspend` 扩展函数与服务端 `Abstract*Stub`；`runtime` 承载 `SupervisorService`（`@AndroidEntryPoint` + `:supervisor` 启动任务）、`WorkerService`（经 `WorkerEntryPoint` 接入 Hilt）、`WorkerManager`、`WorkerTree`、`WorkerStore`、`SupervisorDatabase`、`SupervisorAssetFiles`、`RoleFactoryRegistry`（Hilt `@Singleton` 注入，底层保留 `@AutoService` + `ApkServiceLoader` SPI 发现）、`IOUtils`、`QueuedWork`、`ComponentService`、`ServiceBinding`，以及 `Role`/`RoleFactory`/`WorkerEnvironment`、`ISupervisor`/`IWorker`/`IWorkerHost`、跨 AIDL 协程异步交接原语 `ParcelCancellableContinuation<T>`（`IParcelContinuation`/`ParcelResult`/`IAsyncCancel`/`ParcelableSlz`/`ParcelableList`）、通用共享内存字节流 `SharedByteStream`（依赖纯 Protobuf `//contracts/proto:stream_proto_jvm`）与对应 Parcel 契约 |
| `framework/uds/` | Kotlin | 基于 `LocalSocket` 的 AF_UNIX `Socket`/`ServerSocket` 与工厂，供 App 让 OkHttp 经 `docker.sock` 访问 Docker Engine API |
| `framework/bionic-compat/` | C | 面向 Android API 29+ 的共享 Bionic 兼容静态库（`//framework/bionic-compat` 与细粒度子目标如 `:execinfo`）：以标准 `#include_next` 头文件包装与 `hidden` 符号重定向提供缺失高版本 Bionic API（当前为 API 33 `<execinfo.h>` 的 `backtrace`/`backtrace_symbols`/`backtrace_symbols_fd`，API 33+ 运行期 `dlsym` 委托 `libc.so`，API 29–32 回退 `_Unwind_Backtrace` + `dladdr`），非 Android 平台自动退化为空操作 |

### 运行时、客体、开发者工具与基础设施

| 目录 | 语言 | 职责 |
|---|---|---|
| `contracts/` | Protobuf、Rust | 跨语言单一契约：`contracts/proto/`（Go / JVM / Python / Rust 同源生成）与 `contracts/shim-abi/`（`/dev/shim` 执行接口） |
| `runtime/core/{android,sentry,shim}/` | Kotlin/AIDL、Go、Rust | 核心执行域：`sentry`（gVisor 内核接入、decorfs、Resources、hosted 接缝与[容器引擎](../subsystems/engine/overview.md)，产出 `libgojni.so`）、`shim`（executor 内 DBT 执行端与持久缓存，产出 `libshim.so`，见[执行引擎概览](../subsystems/execution/overview.md)）与 `android`（`EngineRole`、`SentryRole`、`ExecutorRole`、gobind 绑定及 NDK Binder 端点桥接） |
| `runtime/audio/{android,native}/` | Kotlin、Rust + C | 可选的宿主全局音频域：`native` 编译嵌入式 PulseAudio 17.0（4 个 `.so`）、`libsndfile 1.2.2`、`speexdsp 1.2.1`、Oboe 与 `librosetta_audio.so`；`android` 只依赖 `//framework/worker/runtime`，注册常驻顶层 `AudioRole`（`RoleKey("audio")`），见[音频子系统](../subsystems/media/audio.md) |
| `runtime/display/{android,native}/` | Kotlin、Rust + C++ | 可选的宿主显示与媒体域：`native` 承载纯 Rust 标准 Wayland Server、多线程 Kumquat GPU 服务、`VideoServer` 硬件视频解码、`ASurfaceControl`（Tier 1）/ `NativeEglPresenter`（Tier 2）分层呈现与 16 KB 对齐的 `libgfxstream_backend.so` / `librosetta_display.so`；`android` 只依赖 `//framework/worker/runtime`，注册命名子角色 `DisplayRole`（`RoleKey("display")`）与 `VideoDecoderHost`，见[图形与媒体架构](../subsystems/media/architecture.md) |
| `guest/graphics/` | Rust + C/C++ | Linux ARM64 客体标准图形与硬解栈（`libasl-{egl,gbm,gles,vulkan}.so`、无 LLVM Mesa Zink、`libmobileglues.so`、`asl_drv_video.so` 与 Box64 x64 隔离包装），见[渲染栈](../subsystems/media/rendering.md)与[硬件视频解码](../subsystems/media/video.md) |
| `guest/xta64/` | Rust + Box64 C | x64 兼容层，Bazel 直接编排只读 `3rdparty/box64` 与 Rust 逻辑并经 `//tools/xta64-elf-patch` 产出 `boot`，见 [x86_64 兼容层](../subsystems/execution/x64-compat.md) |
| `guest/{glibc,init}/` | Bazel 打包 | 客体只读运行载荷：固定 Debian ARM64 glibc/libgcc（`@guest_glibc`）与静态 `tini`（`--init`） |
| `guest/arcane/` | Go + Node | 静态构建内置 `rosetta/ui` `linux/arm64` OCI 镜像（`ui-image.{tar,json}`），仅对 `//app:__pkg__` 可见 |
| `devtools/{cli,android}/` | Python、Kotlin | 开发者工具域：`cli` 基于 `cosmo-python` + `uv` 打包跨平台双架构（`x86_64` + `aarch64`）纯 Python Fat APE 宿主命令行（`grpclib` + `h2` + `click` + `prometheus-client` + `protobuf`，提供 `devtools runsc` 与 `devtools docker`）；`android` 提供运行在 `:supervisor` 进程的 `DevToolsProvider` 承载 `RunscSession` |
| `bazel/`、`tools/`、`tests/` | Starlark、Kotlin、Go、Rust | 通用构建规则与工具链（`bazel/`）、纯 Kotlin KSP2/Hilt/Lint/APK 打包与根目录 Gradle IDE 桥接（`tools/{ksp2-bridge,hilt-bridge,lint-bridge,apk-packer,gradle-bridge}`）、代码生成器（`gobind-bazel`、`hosted-abi`、`stateify`、`uniffi-bindgen`、`xta64-*`）、设备总控（`//tools/device`）、systrap 同步与基准/集成测试，不进入产品 |
| `3rdparty/` | — | 9 个只读子模块（组织 fork 与原版上游源码树），见[第三方依赖](../development/third-party.md) |

一个进程只能有一个 Go 运行时，所有导出的 Go 包在 `runtime/core/sentry` 里一次经 `tools/gobind-bazel` 绑定成 `libgojni.so` 与 `com.github.rosetta.sys.core.gobind` 下的 Java 类及 Kotlin 协程封装（`GoAsync.kt`、`<Pkg>Async.kt`、`Suspend<Iface>.kt`）。不为每个角色新建模块；原生库在对应角色初始化时加载，模块依赖不触发 Go/Rust 初始化。

## Kotlin 的分层

| 层 | 内容 |
|---|---|
| 通用框架层（`framework/{worker,startup,uds}`） | `framework/worker/runtime` 承载 `SupervisorService`、`WorkerService`、`WorkerManager`、`WorkerTree`、`WorkerStore`、`SupervisorDatabase`、`SupervisorAssetFiles`、`RoleFactoryRegistry`、`ApkServiceLoader`、`IOUtils`、`QueuedWork`、`ComponentService`、`ServiceBinding` 及 DI 绑定；`framework/startup` 承载声明式并发启动 DAG 引擎与 KSP Hilt 生成器 |
| 扩展点 | `Role`/`RoleFactory`（Worker 进程里的固定职责，支持常驻顶层与具名子 Worker），标注 `@AutoService` 并由 `ApkServiceLoader` 发现、经 Hilt 注入为 `@Singleton RoleFactoryRegistry` |
| 子系统角色层（`runtime/{core,audio,display}/android`） | `EngineRole`、`SentryRole`、`ExecutorRole`、`AudioRole`、`DisplayRole` 及对应辅助类与专属 AIDL/Parcel；Factory、Arguments 与 Binder 放在同名类内 |
| 记录层（`framework/worker/runtime`） | Supervisor 的 `WorkerStore`/`WorkerDao` 保存公共出生快照与 Worker 父子关系；框架不强制 Role 依赖 `SupervisorDatabase` |

角色专用实现放在角色类内，WorkerService 只处理共同的宿主逻辑，见[角色与 Factory](../subsystems/workers/roles.md)与 [Worker 进程树](../subsystems/workers/management.md#进程树)。

## Go 的主要位置（`runtime/core/sentry/`）

| 路径 | 内容 |
|---|---|
| `runtime/core/sentry/bind` | 只服务 gobind 绑定的导出，见[原生绑定边界](../subsystems/ipc/native-bindings.md) |
| `runtime/core/sentry/pkg/roles/sentry` | sentry 角色 |
| `runtime/core/sentry/pkg/engine` | 容器引擎：进程内的 dockerd、differ、task 运行时与 bridge 网络，见[容器引擎](../subsystems/engine/overview.md) |
| `runtime/core/sentry/pkg/logcat` | Go 侧写 Android 日志缓冲的唯一包装：Sentry 的 gVisor 日志与 engine 的 dockerd 日志 |
| `runtime/core/sentry/pkg/sentry/fsimpl/decorfs` | [decorfs](../subsystems/storage/overview.md) |
| `runtime/core/sentry/pkg/sentry/gateway` | 容器 eth0 的 NAT 网关、DNS 与发布端口，见[容器网络](../subsystems/kernel/network.md) |
| `runtime/core/sentry/pkg/hosted/{goasync,host,proxy,control}` | 双向异步协程模板接口、宿主与地址空间代理，不识别 Worker 组件槽 |
| `runtime/core/sentry/pkg/hosted/files` | 映射 FD 关联，执行端对应 `runtime::files`，见[映射文件](../subsystems/ipc/mapping-files.md) |
| `runtime/core/sentry/assets` | Resources/ResourceManager；Sentry 选择挂载点，decorfs 提供通用只读目录挂载，见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) |

## KSP 的职责

```mermaid
flowchart TB
    Annotation["@RosettaProcess(count=512, name=worker)"] --> Processor["KSP2 Service 生成器"]
    Processor --> Classes["WorkerServiceGroup<br/>Process0…511"]
    Processor --> Index["Count / of(index)<br/>零反射组件索引"]
    Processor --> Manifest["非导出 Service 清单<br/>:worker0…511"]
```

注解只有 `count` 和 `name`，生成普通 Service 子类、进程名、零反射索引和非导出 manifest 条目（通过 `//tools/ksp2-bridge` 在 Bazel 沙箱内确定性输出）。统一组件池上限 512，所有角色共用，不预启动进程。角色注册（AutoService/ServiceLoader）与构建边界见[角色与 Factory](../subsystems/workers/roles.md)。
