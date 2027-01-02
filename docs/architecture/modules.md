# 仓库布局与模块职责

[文档目录](../README.md) · [总体架构](overview.md) · [构建指南](../development/building.md) · [质量检查](../development/quality.md) · [术语表](../guide/glossary.md)

**App 负责调用框架；核心运行时与执行端只提供通用机制，不反向依赖 App 的业务代码或资源。** 全仓采用“**12 个顶层分类（Level 0）→ 内聚模块（Level 1）→ 标准语言目录（Level 2）**”的三级结构，单向无环的依赖方向由 Bazel `visibility` 和 `//bazel/lint:repo_layout_test` 自动强制校验。

```mermaid
flowchart TB
    App["app/ · Rosetta 产品壳、:webui、13 Split 与 AAB 打包"] --> Runtime["runtime/ · 10 个平级宿主运行时域（域间零依赖）"]
    App --> Guest["guest/ · 7 项 ARM64 客体载荷（EROFS 与 Wine PE）"]
    App --> DevTools["devtools/ · 宿主 Fat APE CLI 与 DevToolsProvider"]
    App & DevTools --> Framework["framework/ · 12 个跨领域通用与容器框架"]
    Runtime --> Framework
    Runtime --> Bindings["bindings/ · 14 个外部第三方原生库独立封装"]
    Guest --> Framework
    Framework --> Bindings
    App & DevTools & Runtime & Guest & Framework & Bindings --> Contracts["contracts/ · 唯一跨语言契约源（Proto · AIDL · Parcel · D-Bus · ABI）"]
```

工程基础设施目录 `bazel/`、`tools/`、`tests/`、`3rdparty/` 和 `docs/` 与产品代码隔离：`tools/` 只在构建期运行，`tests/` 不打进产品包，`docs/` 禁止放构建文件，也不允许被任何构建目标引用。

---

## 目录组织规范

本节为全仓唯一权威的目录治理规范，由 `//bazel/lint:repo_layout_test` 在 CI 自动校验。

### 1. 封闭 12 顶层分类（Level 0）与依赖 DAG

除 Gradle Wrapper 目录 `gradle/` 外，仓库根限定为以下 12 个顶层目录：

| 分组 | 顶层目录 | 职责定位 | 允许依赖的顶层目录 |
|---|---|---|---|
| 产品与入口 | `app/` | Rosetta Android App、Macrobenchmark、宿主原生 `app/webui/`、共享字体镜像与 `app/artwork/` | `runtime/`、`guest/`、`devtools/`、`framework/`、`bindings/`、`contracts/` |
| 产品与入口 | `devtools/` | 宿主开发者 CLI（`devtools/python/{common,cli}/`）与 `:supervisor` `DevToolsProvider`（`devtools/kotlin/`） | `framework/`、`contracts/`（零 `runtime/` 依赖） |
| 运行时与客体 | `runtime/` | 10 个平级宿主运行时域：`sentry`、`executor`、`engine`、`graphics`、`audio`、`bluetooth`、`camera`、`codec`、`inference`、`tpm` | `framework/`、`bindings/`、`contracts/`（10 域间双向零依赖） |
| 运行时与客体 | `guest/` | 打入 EROFS 挂至 `/mnt/asl/opt/*` 的 7 项 ARM64 客体载荷：`audio`、`codec`、`glibc`、`graphics`、`inference`、`init`、`xta64` | `framework/foundation/rust/core`、`contracts/` |
| 基础与契约 | `framework/` | 12 个自研通用与容器框架：`foundation`、`container`、`binder`、`hilt`、`startup`、`process`、`gobind`、`grpcjsb`、`decorfs`、`netstack`、`dbus`、`media` | `bindings/`、`contracts/` |
| 基础与契约 | `bindings/` | 14 个外部第三方原生库与 Prefab 独立共享库封装及安全绑定 | 外部 `@*`、`contracts/` |
| 基础与契约 | `contracts/` | 唯一跨语言/跨进程契约源：`proto/`、`aidl/`、`parcel/`、`dbus/`、`abi/{go,rust}/` | 外部 `@*`（零向上依赖） |
| 工程基础设施 | `bazel/` | 项目无关命名的构建规则、工具链、第三方 overlay、补丁与静态门禁 | — |
| 工程基础设施 | `tools/` | 20 个离线构建期代码生成、打包与 Android Studio 桥接工具 | 仅 `contracts/` |
| 工程基础设施 | `tests/` | 15 个独立测试与真机编排套件（`tests/build/` 为被忽略报告目录） | 按需消费被测层 |
| 外部与文档 | `3rdparty/` | 6 个只读组织 fork 子模块（分支 `rosetta`），构建期零写入 | — |
| 外部与文档 | `docs/` | 六层读者文档、文档静态资产（`docs/assets/`）与临时 `todo/`，禁放 `BUILD.bazel` / `.bzl` | — |

### 2. 模块内语言目录与归属规则（Level 1 → Level 2）

- **模块命名**：Level 1 使用 `kebab-case`，按真实能力域命名，不设无边界的杂物目录。
- **多语言分目录、单语言不套壳**：模块包含 2 种及以上语言时，在 Level 2 按完整小写语言名分目录（`kotlin`、`rust`、`go`、`python`、`cpp`、`c`、`js`、`ts`，可选 `assets`）；只有 1 种语言的模块直接在模块根目录放源码，不必多套一层语言目录（1–2 个薄 FFI 胶水文件归在主语言目录即可）。
- **Kotlin 源根与全语言「单目录单模块」铁律**：全仓所有非 `.kts` 的 `.kt` 文件都必须放在 `src/{main,test,androidTest}/kotlin/` 下。`kt_android_module` 宏内置了固定名称的哨兵目标 `_single_kt_android_module_guard`，并在宏内固定 `srcs = glob(["src/main/kotlin/**/*.kt"])`；如果同一目录下写了第 2 个模块，Bazel loading 阶段会立刻报错。同时，`//bazel/lint:repo_layout_test` 会用零例外的 AST 门禁（附结构化 `[CODE]` 错误码）检查以下四条规则：
  - **M1（Kotlin/JVM 单包上限）**：单个包里最多只能有 1 个 `kt_android_*` 目标（含 `testonly`），以及最多 1 个带 `srcs` 的非 `testonly` JVM/Android 模块，禁止对 `src/main/kotlin` 使用 `exclude`。
  - **M2（容器目录与叶模块分离）**：同一目录不能既有 `src/main/kotlin/` 又有子包；父目录 `BUILD` 也不得越界直接引用独立子目录的源码。
  - **M3（Gradle 9 IDE Sync 扁平路径唯一性）**：`BazelIdeSync.toGradlePath` 只保留 `:app:base`，其余库模块统一映射为单层扁平路径并显式绑定 `projectDir`，保证全局无冲突。
  - **M4（Rust / Go / Python 单包与 Go cgo 约束）**：Rust 单包内 `crate_name` 唯一；Go 单包手写 `go_library` 最多 1 个、禁止越界引用子目录 `.go`，且除 `framework/foundation/go/`、`framework/gobind/go` 与 `runtime/sentry/go/pkg/hosted/host` 外禁止 Go 库/测试开启 `cgo = True`；Python 单包 `py_library` 最多 1 个。
- **新增代码归属规则**：跨进程/跨语言契约 → `contracts/`；外部第三方 C/C++ 库 → `bindings/`；2 个及以上领域复用的自研通用机制 → `framework/`；宿主 Employee 服务及同域客户端 → `runtime/<domain>/`；容器内组件 → `guest/<domain>/`；产品壳、UI 与品牌素材 → `app/`；构建或测试工具 → `tools/` 或 `tests/`。

---

## 各层模块清单

### 1. 应用与开发者工具（`app/`、`devtools/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `app/` | Bazel | 顶层分发打包与审计中心：14 模块 AAB、13 Split APK、单体 APK 与权限/FGS 清单聚合，见[构建指南](../development/building.md) |
| `app/base/` | Kotlin | `base.apk` 产品壳（零可选扩展代码依赖）：`MainShellActivity`、`MainFragment`、常驻 WebView、同源 gRPC 宿主与统一权限弹窗，见[App 与启动架构](app-ui.md) |
| `app/webui/` | Go、Kotlin、TS | 宿主原生管理界面（上游为 BSD-3-Clause 协议的 Arcane）：独立的 `:webui` `LifecycleService`（不属于 `EmployeeService`）、经 `gobind` 封装的 `libasl.webui.so`，以及压缩打包进 `assets/webui/` 的 SvelteKit 前端，见 [app/webui/AGENTS.md](../../app/webui/AGENTS.md) |
| `app/devtools/` · `app/graphics/` | Kotlin | 分属 `split_devtools`（`DevToolsFragmentContributor`）与 `split_graphics`（`DisplayActivityOverride`、`DisplayShellActivity`、转场与 HUD，资源 ID `0x81`）的 UI 桥接分包 |
| `app/fonts/` · `app/artwork/` · `app/benchmark/` | Bazel / PNG / Kotlin | 16 KiB `libasl.erofs.fonts.so` 共享字体、启动页构建期原图（[看板娘设定](../assets/mascot.md)）与 Macrobenchmark Profile 采集 |
| `devtools/python/{common,cli}/` · `devtools/kotlin/` | Python、Kotlin | 宿主跨平台 Fat APE `assets/host/devtools` 与 `:supervisor` `DevToolsProvider`（归属 `split_devtools`，资源 ID `0x80`，零 `runtime/` 依赖） |

### 2. 通用框架与契约（`framework/`、`bindings/`、`contracts/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `framework/foundation/` | Go、Kotlin、Rust | 跨语言基础底座：`kotlin/{core,net,io,uds}` 4 平铺子模块（`ProcessContext`、`AssetSlices`、`ErofsArchive`、`ZipArchiveInspector`/`Elf64Inspector`、`AndroidCaCertStore`）、`go/{logcat,proctitle,statx,dirent,multinetwork,sysfonts,ifaddrs}` 唯一 OS/NDK cgo 封装层，以及 `rust/{core,ndk,jni}`（`asl_foundation` 含纯 `std` `sync` 与 Android Bionic `sys`、图形/媒体 NDK `asl_ndk_compat` 与 UniFFI 桥），见 [framework/AGENTS.md](../../framework/AGENTS.md) |
| `framework/container/` | Go、Kotlin | 容器领域契约层（零 Go/Rust 运行库依赖）：`go/mountspec` 路径常量、`kotlin/driver`（`ContainerDriver`/`HostFontImage` SPI）与 `kotlin/control`（`SentryControl` 等接口） |
| `framework/binder/` · `framework/hilt/` · `framework/startup/` | Kotlin | `@BinderService` 协程 RPC 与 `BinderDiscovery`（[Binder RPC](../subsystems/ipc/binder.md)）、跨 Split Hilt 2.61 桥接、按进程路由的并发启动 DAG |
| `framework/process/` | Kotlin | 通用多进程 Supervisor/Employee 框架，拆为轻量契约 `api/` 与编排 `runtime/`（`SupervisorService`、Room、动态 FGS 与槽位交接），见[服务与进程树](../subsystems/process/architecture.md) |
| `framework/gobind/` · `framework/grpcjsb/` | Go、Kotlin、TS | 唯一共享 Go ↔ Kotlin C ABI 运行时与通用 WebView 同源 gRPC 桥接 |
| `framework/decorfs/` · `framework/netstack/` | Go | 零 gVisor 依赖的宿主元数据引擎（[decorfs](../subsystems/decorfs/overview.md)）与 `netring`/NAT 网关/DNS 库（[容器网络](../subsystems/kernel/network.md)） |
| `framework/media/` · `framework/dbus/` | Rust | 跨进程 `AhbPool`/GLES3 媒体原语（`asl_media`）与无 Broker P2P D-Bus 服务端底座（`asl_dbus`） |
| `bindings/` | C/C++、Rust、Bazel | 14 个外部原生库独立 `.so` 封装、就近 `overlay.BUILD.bazel` 与安全绑定，见 [bindings/AGENTS.md](../../bindings/AGENTS.md) |
| `contracts/` | Proto、AIDL、Kotlin、Rust、Go | `proto/{asl,gobind,grpcjsb}/`、`aidl/executor/`、`parcel/`、`dbus/`（7 模块 / 8 接口自动生成 Go 客户端）与 `abi/{go,rust}/` |

### 3. 运行时、客体与基础设施（`runtime/`、`guest/`、`bazel/`、`tools/`、`tests/`、`3rdparty/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `runtime/sentry/` · `runtime/executor/` · `runtime/engine/` | Go、Kotlin、Rust | 容器内核与内置 USB（`libasl.sentry.so`）、动态二进制翻译执行端 `shim`（`libasl.executor.so`）与容器引擎（`libasl.engine.so`，Kotlin 侧拆为纯接口 `kotlin/api` 和实现 `kotlin/core`） |
| `runtime/{graphics,audio,codec,camera,bluetooth,tpm,inference}/` | Kotlin、Rust（+C++） | 7 个可选扩展运行时域，域间双向零依赖。其中 `graphics/kotlin/` 拆为平级的 `api`/`server`/`client`，3 个 Vulkan 驱动分包为 `hasCode="false"` 纯原生分包；`inference/kotlin/` 拆为平级的 `api`/`core`，外加 `qnn`/`neuropilot` 厂商分包 |
| `guest/` | Rust、C/C++、Assets | 7 项 ARM64 客体载荷（`audio`/`codec`/`glibc`/`graphics`/`inference`/`init`/`xta64`），打入 `libasl.erofs.{core,features.*}.so` 与 Wine PE DLL |
| `bazel/` · `tools/` · `tests/` · `3rdparty/` | Starlark、多语言 | 通用构建规则与门禁、20 个离线工具、15 个测试与真机编排套件（[测试索引](../testing/overview.md)）及 6 个只读 fork 子模块（[Fork 补丁](../development/forks.md)） |

运行时加载与调度遵守三条约束：

- **Go 单运行时约束**：受 Go `c-shared` 构建模式限制，同一个进程生命周期内只能承载一个 Go 运行时。因此 `libasl.engine.so`、`libasl.sentry.so` 和 `libasl.webui.so` 分别跑在独立进程中，共用唯一的 `//framework/gobind/kotlin`。
- **原生库懒加载**：Go 和 Rust 原生库不在应用启动时一次性加载，而是在对应 Employee 首次初始化时按需加载。
- **Kotlin 线程池约束**：生产代码的后台调度统一收口到 `QueuedWork` 和 `Dispatchers.IO`，并通过 Android Lint 的 `ForbiddenImport` 规则禁止私自新建 `HandlerThread` 或线程池。

---

## Kotlin 分层与 Go Monorepo 映射

### Kotlin 四层结构

| 层级 | 模块范围 | 职责 |
|---|---|---|
| **通用框架与契约** | `framework/{foundation,container,binder,hilt,process,startup}`、`contracts/parcel/*` | Android 基础原语、容器 SPI、协程 Binder、跨 Split Hilt 与 Supervisor/Employee 底座 |
| **服务扩展点** | `EmployeeService` / `ManagedSessionService` / `EmployeeFactory` / `EmployeeLaunchPolicy` | 业务服务继承无参 `EmployeeService`，并用 `@AutoService(EmployeeFactory::class)` 注册，由 Hilt 自动注入启动上下文 |
| **子系统服务** | `runtime/*/kotlin`（10 域）与 `runtime/graphics/kotlin/client` | 仅依赖 `framework/process/api` 与 `framework/container/kotlin`，承载各 Employee 实现 |
| **持久化记录** | `framework/process/runtime`（`EmployeeStore` / `SupervisorDatabase` / `EmployeeSlotHandoff`） | 只由 `:supervisor` 读写公共的启动（出生）快照与槽位交接状态，业务服务本身零 Room 依赖 |

### Go 单根 Monorepo（仓库根 `go.mod`）

全仓 Go 代码统一归属仓库根目录的单一 `go.mod`（importpath 与仓库目录路径 1:1 对应；只有 `tools/stateify/go.mod` 独立隔离）：

| 路径 | 内容 |
|---|---|
| `contracts/proto` · `contracts/abi/go/{hosted,netring}` | 跨语言 Go Protobuf 生成包与共享内存/虚拟网卡 ABI 单源 |
| `framework/{decorfs,netstack,gobind/go,container/go/mountspec,foundation/go}` | 中立宿主存储、网络栈、GoBind 运行时、挂载路径常量与 OS/NDK cgo 基础原语 |
| `app/webui/go` · `runtime/engine/go` | 宿主原生 WebUI（`libasl.webui.so`）与容器引擎（`libasl.engine.so`） |
| `runtime/sentry/go/pkg/{sentry,sentry/boot,sentry/platform/asl,sentry/extensions,sentry/fsimpl,hosted}` · `runtime/sentry/go/assets` | Sentry 引导、树外 `platform/asl`、9 项虚拟设备扩展、薄 VFS 适配、NDK Binder 通道与多 EROFS 资源交付 |

---

## 虚拟槽位清单生成

```mermaid
flowchart TB
    Rule["bazel/rules:process_manifest.bzl · process_slot_manifest(count=512)"] --> Manifest["AndroidManifest.xml · 512 非导出虚拟 Service 槽位（EmployeeSlot0..511）"]
    Rule --> Consts["EmployeeSlotManifest · COUNT / CLASS_PREFIX / PROCESS_PREFIX"]
    Manifest --> SCF["SplitComponentFactory · EmployeeServiceOverride.instantiate"]
```

Bazel 规则 `//bazel/rules:process_manifest.bzl` 在构建期确定性生成 512 个非导出虚拟 `<service>` 清单声明，以及零反射常量对象 `EmployeeSlotManifest`。这 512 个槽位由所有服务类型共用、平时不预启动进程；运行期由 `SplitComponentFactory` 配合 `EmployeeServiceOverride` 拦截并直接实例化目标 `EmployeeService` 子类，详见[服务、进程树与管理链](../subsystems/process/architecture.md)。
