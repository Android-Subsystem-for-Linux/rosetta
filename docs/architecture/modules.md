# 模块职责与 KSP

[文档目录](../README.md) · [总体架构](overview.md) · [构建](../development/building.md) · [术语表](../guide/glossary.md)

**App 是框架的调用方。核心运行时与执行端提供通用机制，不依赖 App 的业务代码、资源或示例配置；调用方更换 rootfs 或普通程序时，不需要修改框架。** 仓库采用按业务域内聚的顶层布局，单向依赖方向由 Bazel `visibility` 强制守护，边界见[职责边界](../../AGENTS.md#框架与应用的职责边界)和[构建](../development/building.md)。

```mermaid
flowchart TB
    App["app/ · UI / 业务调用方<br/>@HiltAndroidApp · Compose · DataStore"] --> Core
    App -. "可选容器引擎" .-> Engine["runtime/engine/{android,native}<br/>EngineTrade · dockerd · containerd · libasl.engine.so"]
    App --> DevTools["devtools/android<br/>DevToolsProvider（:boss）"]
    App --> Startup["framework/startup<br/>并发启动 DAG 框架"]
    App --> DispClient["runtime/display/client/{android,native}<br/>DisplayActivity · DisplayClient"]
    App -. "可选工种" .-> MediaExt["runtime/{audio,codec,camera}<br/>AudioTrade · CodecTrade · CameraTrade"]
    App -. "可选工种" .-> DevExt["runtime/{bluetooth,tpm}<br/>BluetoothTrade · TpmTrade"]
    App -. "可选工种" .-> Display["runtime/display + guest/graphics<br/>DisplayTrade · KMS · evdev · Kumquat"]
    Engine --> Core
    DevTools --> Core
    subgraph Core["runtime/core/{android,assets,sentry,shim}"]
        K["runtime/core/android（Kotlin）<br/>SentryTrade · ExecutorTrade · AssetFileProvider"]
        G["runtime/core/sentry（Go）<br/>gVisor Kernel · fsimpl/decorfs · libasl.core.sentry.so"]
        S["runtime/core/shim（Rust）<br/>executor DBT · libasl.core.shim.so"]
        K -->|"gobind_android_library"| G
        G -->|"IExecutor NDK Binder"| S
        K -->|"UniFFI + JNA 构造 NDK Binder"| S
    end
    Engine & G --> FwGo["framework/{decorfs,netstack} · framework/foundation/go<br/>宿主存储 · 虚拟网络 · logcat/stdio · proctitle"]
    K & Engine --> FwGobind["framework/gobind<br/>Kotlin JNA 运行时 · rt Go 运行时"]
    K & Engine & MediaExt & DevExt & Display --> Proc["framework/process/runtime<br/>Boss · EmployeeService · Trade SPI · 动态 FGS"]
    Proc & FwGobind --> FwJvm["framework/foundation/jvm<br/>Android 基础底座 · JNA NDK · libasl.foundation.jvm.so"]
    Proc --> Binder["framework/binder<br/>@BinderService 协程 Binder RPC"]
    Proc --> Startup
    MediaExt & Display --> FwMedia["framework/{media,libyuv,compat/ndk}<br/>AhbPool · MediaImageReader · EglBlitter"]
    DevExt --> FwDev["framework/{bluez,libtpms}<br/>libbluez_shared.so · libtpms.so · libcrypto.so"]
    S --- X["guest/xta64（Rust + Box64）<br/>x64 兼容层"]
    MediaExt --- GCodec["guest/codec/vaapi<br/>asl_drv_video.so"]
    FwMedia & FwDev & Display & GCodec --> FwRs["framework/foundation/rs<br/>asl_foundation（纯 std 零依赖 sync 底座）"]
    Contracts["contracts/{proto,parcel,dbus,abi}<br/>全仓单一契约源"] --> Core & Engine & FwGo & MediaExt & DevExt & Display & DevTools & HostCLI["devtools/cli<br/>Cosmo Python Fat APE"]
    KSP["framework/process/{annotations,ksp}<br/>512 个 Service + 索引 + manifest"] --> Proc
```

---

## 仓库目录与顶层模块

### 1. 应用与通用框架层（`app/`、`framework/`）

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `app/` | Kotlin（Compose / Hilt） | 单 Activity（`MainActivity` + `MainStage`）客户端：承载仪表盘 WebView（`DashboardHost`）、全屏显示（`DisplayScreen`）、`DashboardStartupTasks` 冷启动 DAG、统一权限弹窗、DataStore 与 Baseline/Startup Profile；打包时汇入 `guest/arcane` 镜像与各子系统原生库/资产，核心框架不感知 Arcane |
| `app/benchmark/` | Kotlin（Macrobenchmark） | Baseline/Startup Profile 生成器与冷启动基准，产出 `app/profiles/{baseline,startup}-prof.txt` 供 Release 构建打包 |
| `framework/binder/` | Kotlin | 通用 Kotlin 协程 Binder RPC 框架（`annotations` / `ksp` / `runtime`）：纯 Kotlin `@BinderService` / `@Oneway` 接口声明，KSP2 生成强类型 `Proxy`/`Stub`；进程级单例 `BinderReplyRouter` 多路复用在途 `suspend` 回包（O(1) `BinderProxy`）、FIFO `TX_CANCEL` 双向取消与 `BinderCallbackRegistry` |
| `framework/startup/` | Kotlin | 声明式并发启动 DAG 框架（`annotations` / `core` / `hilt` / `ksp`）：支持 `@Task`/`@Trigger` 按进程路由（主进程与 `:boss` 各自触发，`:employee*` 零任务）、单飞缓存与传递失效 |
| `framework/process/` | Kotlin | 通用多进程 Boss/Employee 框架（`annotations` / `ksp` / `runtime`）：KSP2 生成 512 槽位 Service 子类、零反射索引与清单；`runtime`（零 Protobuf 依赖、零硬件权限硬编码）基于 `LifecycleService`、`framework/{foundation/jvm,binder}` 与 `contracts/parcel/process` 提供 `BossService`、`BossClient`（客户端引用计数租约）、`BossFgsController`（运行期自省 Manifest 掩码 + 5 s 降级宽限）、`EmployeeService`、`EmployeeHostBridge`（托管 `ForegroundLease` 与重启重放）、`TradeLaunchPolicy`（`OnDemand`/`Persistent`/`SharedSingleton`）、进程树、Room 存储与 SPI 注册表 |
| `framework/foundation/jvm/` | Kotlin + Rust | 通用 Android / JVM 基础底座（`com.github.asl.foundation`）与轻量零 Tokio 原生底座 `libasl.foundation.jvm.so`（Cargo `asl-foundation-jvm` / crate `asl_foundation_jvm`，UniFFI 0.33 绑定 `com.github.asl.foundation.bindings`）：根包提供 `ApkServiceLoader`、`RuntimePermission`/`RuntimePermissionRegistry` 统一权限 SPI、`KeyStoreEnvelope`（AndroidKeyStore AES-256-GCM 共享信封）、`QueuedWork` 与 `SystemCleaner`（API 33+ 委托系统 `SystemCleaner`，API 29–32 零独占线程协程回收）；`.sys` 封装 JNA NDK 互操作（`LibAndroid` 的 `ANativeWindow_*` 与 `LibBinderNdk` 的 `AIBinder_*`）；`.io` 提供 `IoUtils`（`openProxyFd`/`openPipe`/`openNonAsset`）与共享内存通道 `SharedReadableChannel`/`SharedWritableChannel`；`.uds` 提供 Rust 驱动的 AF_UNIX `UnixSocket`/`UnixServerSocket` |
| `framework/foundation/go/` | Go | 中立 Android/Linux 系统 Go 基础底座（保留独立子包）：`logcat` 封装 Android `liblog` 日志写入（Sentry 与 dockerd 共用）并提供可选 `logcat/stdioinit`（经 `init_deps` 注入业务 `c-shared` 库，通过 `unix.Pipe2(O_CLOEXEC)` + `unix.Dup3` 重定向 stdout/stderr 与标准 `log` 至 `GoLog`）；`proctitle` 写入 `/proc/self/task/<pid>/comm` 与栈上 `argv` 区设置宿主进程显示名 |
| `framework/foundation/rs/` | Rust | `asl-foundation` / `asl_foundation`：纯 `std` 零外部依赖（`#![forbid(unsafe_code)]`）的宿客共享 Rust 基础底座，提供 `sync` 不中毒锁原语与扩展 trait（`lock_unpoison`/`read_unpoison`/`write_unpoison`、`MutexUnpoisonExt`/`RwLockUnpoisonExt`/`CondvarUnpoisonExt`），供宿主框架/工种与客体图形/编解码 crate 共用 |
| `framework/decorfs/` | Go | 零 gVisor 依赖的中立宿主文件系统存储与元数据引擎（`Host`/`HostFile`、256 桶锁、`AFS2`/`AFM2`、`l2s`、`Scrub` 与 `internal/statx` API 29 回退），仅依赖 Go 标准库与 `golang.org/x/sys/unix`，供 `runtime/engine/native` 与 `runtime/core/sentry/pkg/sentry/fsimpl/decorfs` 共用 |
| `framework/gobind/` | Kotlin + Go | 跨语言 Go ↔ Kotlin 共享双端运行时：Kotlin 侧手写 `kt_android_module` 提供全 APK 唯一的 `GoRuntime`（JNA 5-callback、`HandleMap`、`Dispatchers.IO` 回调作用域、单进程单 Go 库加载守卫）、8 槽有界无锁池 `GoCallFrame`（纯 `Native.malloc(4096)`，16 B 帧头 + 4080 B 内联区）、原生字节序 `GoBufferWriter`/`GoBufferReader` 与 `GoException`，委托 `//framework/foundation/jvm` `SystemCleaner` 回收原生句柄；Go 侧手写 `framework/gobind/rt`（`package gobindrt`）提供 LP64 C ABI 垫片、`sync.Pool` 帧池、`binary.NativeEndian` 编解码与句柄/取消/回调表，配合 `tools/gobind/{extract,codegen}` 与 `//bazel/rules:gobind.bzl` 支撑多 Go 工种按纯 C ABI 编译独立 `.so` |
| `framework/netstack/` | Go | 中立用户态虚拟网络库（零 gVisor 内核依赖）：`netring` 实现基于 `memfd` + `eventfd` 的共享内存虚拟网卡环；`gateway` 基于 `gvisor/pkg/tcpip` 提供多网桥共享与沙箱 NAT 网关、DNS 与端口发布转发 |
| `framework/compat/ndk/` | Rust | `asl_ndk_compat`：收口 NDK API 29 `ASurfaceControl`/`EGL`/`GLES3`/`AHardwareBuffer` `bindgen` 绑定（含 `EglApi`、`EglRecordableContext`、`OwnedAhb` 与 Unix socket 传递）及运行期 `dlsym` 封装的超 API 29 与私有 NDK 符号（系统属性、API 31+ `AHardwareBuffer_getId`、API 33+ ADPF、`@hide` `AHardwareBuffer_getNativeHandle`、API 30/31 `ASurfaceTransaction`） |
| `framework/compat/webview/` | JS / Starlark | 面向 Android 10+（Chromium 74+）老版本 WebView 的离线静态前端后处理工具（归属根 `pnpm workspace` 并消费通用 `//bazel/toolchains/pnpm` 工具链）与 `webview_compat_dist` Bazel 规则（Tailwind v4 CSS 降级、ES 语法校验、polyfill/主题色脚本与能力探测加载器，零业务耦合） |
| `framework/media/` | Rust | `asl_media`：跨进程媒体原语共享库（`runtime/{codec,camera,display}/native` 共用），提供 `MediaImageReader`/`OwnedAImage`、持久池化跨进程 `AhbPoolSender`/`AhbPoolReceiver`、GLES3 `EglBlitter`、`RawMmap` + 密封 `memfd` 校验、`SYNC_IOC_MERGE` 围栏合并与 `SOCK_SEQPACKET` 辅助 |
| `framework/dbus/` | Rust | `asl_dbus`：点对点 D-Bus（`zbus 6.7.0`，无 `dbus-daemon`，支持 `AuthMode::External` 同 UID 校验与 `AuthMode::Anonymous`、原生 `SCM_RIGHTS` FD 传递）通用服务端底座（`P2pDbusServer`）与 `syscalls::Errno` ↔ `dev.asl.Error.<NAME>` 双向映射 |
| `framework/bluez/` | Rust / C++ / C | 原版上游 BlueZ 5.88 `LGPL-2.1-or-later` 7 份共享核心源码与自研 epoll/timerfd 反应堆编为独立 16 KB 对齐 `libbluez_shared.so`（动态链接 `libc++_shared.so`），含 `bluez_license_audit_test` 零 GPL-2.0+ 门禁与 `bindgen` 安全封装 `asl_bluez`，供 `runtime/bluetooth/native` 消费 |
| `framework/libtpms/` | Rust / C | 独立 16 KB 对齐 `libcrypto.so`（OpenSSL `4.1.1.bcr.2`）与 `libtpms.so`（`v0.10.3`）的编译审计与 `bindgen` 安全封装，供 `runtime/tpm/native` 消费 |
| `framework/{adrenotools,game-activity,libyuv,mimalloc,oboe,pulseaudio,zstd}/` | Rust / C++ | 独立封装与审计的第三方原生库与 Jetpack Prefab：`mimalloc`（`libmimalloc.so`）、`zstd`（`libzstd.so`）、`oboe`（Oboe 1.11.2 `liboboe.so` + `cxx.rs`）、`pulseaudio`（PulseAudio 17.0 / `libsndfile` / `speexdsp` 共 6 个 `.so` + `bindgen`）、`libyuv`（`libyuv.so` NEON/SVE2 转换）、`adrenotools`（4 个 `.so` + 自定义 Vulkan 驱动按需装载）、`game-activity`（Jetpack `GameActivity` 4.4.2 Prefab + `bindgen`） |

### 2. 契约、运行时、客体载荷与基础设施

| 目录 | 语言 | 核心职责与边界 |
|---|---|---|
| `contracts/` | Protobuf、Kotlin、Rust、Go、AIDL | 全仓单一契约源：`contracts/proto/asl/{devtools,hosted}/`（`:proto_jvm`、`:hosted_go`、Python 与 Rust 同源生成）与 `contracts/proto/gobind/ir.proto`（`:gobind_ir_go`、`:gobind_ir_java`，独立于 `:all_protos`）、`contracts/parcel/{process,hosted,display,tpm}/`（4 套 Android 跨进程 Parcel 契约）、`contracts/dbus/`（5 套跨组件 P2P D-Bus 控制面契约：`Bluetooth1`、`DisplayAgent1`、`Tpm1`、`Camera1`、`Codec1`，Rust `zbus` 单源定义并经 `//bazel/rules:dbus_go.bzl` 自动生成 Go 客户端）与 `contracts/abi/{shim,hosted,netring,executor,kms,input}/`（6 套跨组件二进制/线协议 ABI） |
| `runtime/core/` | Kotlin、Go、Rust | 核心执行域：`assets`（纯 `/mnt/asl` 挂载路径常量与 `SourcePath`，零依赖、零 `embedsrcs`）、`sentry`（容器内核工种，gVisor 内核、薄 `fsimpl/decorfs` VFS 适配层、EROFS `Resources` 与 hosted 接缝，产出 `libasl.core.sentry.so`，零 Moby/BuildKit/Containerd 依赖）、`shim`（DBT 执行端与持久缓存，产出 `libasl.core.shim.so`）与 `android`（纯 Kotlin，`SentryTrade`/`ExecutorTrade`、驻留 `:boss` 的 `AssetFileProvider`，消费 `:sentry_gobind`、`:shim_uniffi` 与 `//framework/gobind`） |
| `runtime/engine/` | Kotlin、Go | 可选容器引擎域：`native`（Go `package engine`，dockerd/containerd/BuildKit 与扁平网桥，产出 `libasl.engine.so`，零 gVisor 内核/`libbinder_ndk`/`libc++_shared.so` 依赖，单向引用 `//runtime/core/assets`）与 `android`（包 `com.github.asl.sys.engine`，注册 `EngineTrade`/`EngineControl`，消费 `:engine_gobind`、`//framework/gobind` 与 `//runtime/core/android` 公开 `SentryControl` 契约） |
| `runtime/display/` | Kotlin、Rust + C++ | 可选宿主显示域：服务端 `native` 组合 `//framework/{adrenotools,dbus,libyuv,media,compat/ndk}`、`//contracts/dbus` 与 `//contracts/abi/{kms,input}` 承载虚拟 DRM/KMS 服务、`ImportedAhbStore`、3D `ColorBuffer` AHB 导出、`evdev` 输入集线器、`AgentBridge`（P2P D-Bus `dev.asl.DisplayAgent1`）、多线程 Kumquat GPU、Tier 1/2 呈现（`libgfxstream_backend.so`、`libasl.display.so`），`android` 注册 `DisplayTrade`；客户端 `client/native`（`libasl.display.client.so`）与 `client/android` 对外暴露开箱即用的 `DisplayActivity` 与 `DisplayClient`（直接转出 UniFFI `DisplayInputClient` 与值类型，内部闭环 `DisplayConnection`、`DisplayClipboardSync`、软键盘、震动与屏幕常亮） |
| `runtime/audio/` | Kotlin、Rust | 可选宿主音频域：`native` 组合 `//framework/{pulseaudio,oboe}` 产出 `libasl.audio.so`（回放 `asl_output` + 麦克风采集 `asl_input`）；`android` 声明 `microphone` FGS 类型与 `RECORD_AUDIO`，注册按需顶层单例 `AudioTrade` |
| `runtime/codec/` | Kotlin、Rust | 可选宿主硬件视频编解码域：`native` 组合 `//framework/{dbus,media,libyuv,compat/ndk}` 与 `//contracts/dbus` 产出 `libasl.codec.so`（P2P D-Bus `dev.asl.Codec1` 异步解码服务、纯 Rust NDK `AMediaCodec` 编码器与持久 AHB 池）；`android` 承载 Java `VideoDecoderHost`（复用 `QueuedWork`）与启动期编码器探测，注册按需空闲退出单例 `CodecTrade` |
| `runtime/camera/` | Kotlin、Rust | 可选宿主摄像头域：`native` 组合 `//framework/{dbus,media,libyuv,compat/ndk}` 与 `//contracts/dbus` 产出 `libasl.camera.so`（P2P D-Bus `dev.asl.Camera1`、UniFFI 0.33 异步 `CameraHost` 回调、CPU `memfd` + 硬件 AHB 零拷贝与多路扇出）；`android`（`enable_hilt=False` 保留 CameraX 1.7.0 原生库）声明 `camera` FGS 类型与 `CAMERA`，注册按需空闲退出单例 `CameraTrade` |
| `runtime/bluetooth/` | Kotlin、Rust | 可选宿主蓝牙域：`native` 组合 `//framework/{bluez,dbus}` 与 `//contracts/dbus` 产出 `libasl.bluetooth.so`（Tokio 异步 UniFFI 0.33 `BluetoothHost` + `NativeStreamHandle`，`bt.sock` P2P D-Bus `dev.asl.Bluetooth1` + `SCM_RIGHTS` `SOCK_SEQPACKET`、MGMT 1.19、BlueZ ATT/GATT、SDP、BLE AD 与流中继）；`android` 基于公开 Android SDK 与 Nordic BLE 注册按需 60 s 空闲退出单例 `BluetoothTrade` |
| `runtime/tpm/` | Kotlin、Rust | 可选宿主软件 TPM 2.0 域：`native` 组合 `//framework/{dbus,libtpms}` 与 `//contracts/dbus` 产出 `libasl.tpm.so`（P2P D-Bus `dev.asl.Tpm1` + 同步 UniFFI）；`android` 注册具名子工种 `TpmTrade`、`EncryptedTpmStateStore`（`KeyStoreEnvelope`）与 `TpmContainerCleanerImpl` SPI |
| `guest/graphics/` | Rust + C/C++ | Linux ARM64 客体图形与会话代理栈（`libasl.graphics.{egl,gbm,vulkan}.so`、无 LLVM Mesa Zink、`libmobileglues.so`、`asl-guest-agent`、`asl-desktop-session` 与 Box64 x64 隔离包装） |
| `guest/codec/` | Rust | Linux ARM64 客体 VA-API 硬件编解码驱动（`guest/codec/vaapi/` → `/mnt/asl/opt/codec/lib/dri/asl_drv_video.so`，同时支持 `/dev/video32` 解码与 `/dev/video33` 编码） |
| `guest/xta64/` | Rust + Box64 C | x64 兼容层：Bazel 直接编排只读 `@box64_src` 归档与 Rust 逻辑，经链接器 `-Wl,--dynamic-linker` 与 `guest_elf_audit` 产出 `boot` |
| `guest/{glibc,init}/` | Bazel 打包 | 客体只读运行载荷：固定 Debian ARM64 glibc/libgcc（`@guest_glibc`）与静态 `tini`（`--init`） |
| `guest/arcane/` | Bazel OCI | 通过 `local_path_override` 消费 fork 原生 Bazel 目标 `@arcane//backend/cmd:arcane`，封装内置 `rosetta/ui` `linux/arm64` OCI 镜像（`ui-image.{tar,json}`），仅对 `//app:__pkg__` 可见 |
| `devtools/{common,cli,android}/` | Python、Kotlin | 开发者工具域：`common` 承载 `devtools/cli` 与 `tools/device` 复用的跨平台检测、ADB 与 HTTP/2 `CONNECT` 底座；`cli` 基于 `cosmo-python` + 根 `uv` Workspace 打包双架构纯 Python Fat APE（`docker` / `runsc` / `display`）；`android` 提供驻留 `:boss` 的 `DevToolsProvider` 与跨进程扩展点机制 |
| `bazel/`、`tools/`、`tests/` | Starlark、Python、Kotlin、Go、Rust | 通用构建规则与工具链（`bazel/`）、KSP2/Hilt/Lint/APK 打包与 IDE 桥接（`tools/{bridge-common,ksp2-bridge,hilt-bridge,lint-bridge,apk-packer,gradle-bridge}`）、资产打包与代码生成驱动（`abi-codegen`、`erofs-packer`、`gobind/{extract,codegen,tests}`、`goexport`、`golangci-driver`、`hosted-abi`、`rust-build-support`、`shim-cache-dict`、`stateify`、`uniffi-bindgen`、`xta64-bindings`）、Python 设备总控（`//tools/device`）与测试，不进入产品 |
| `3rdparty/` | — | 9 个只读子模块（均为组织 fork，工作分支 `rosetta`），见[第三方依赖](../development/third-party.md) |

受 Go `c-shared` 单进程单运行时约束，每个 Employee 进程终生只承载单一工种；各 Go 工种经 `//bazel/rules:gobind.bzl`（`gobind_extract` / `gobind_native_library` 与 `gobind_kotlin_codegen` / `gobind_android_library`）与 `tools/gobind/{extract,codegen}` 分别编为纯 C ABI 的独立 `.so`（`libasl.engine.so` 与 `libasl.core.sentry.so`，各自导出至 `com.github.asl.sys.engine.gobind` 与 `com.github.asl.sys.core.sentry.gobind`），并共用全 APK 唯一的 `//framework/gobind` 纯 Kotlin JNA 运行时（各模块 `GobindModule` 首次调用时惰性触发 `GoRuntime.load("<lib>", this)`，不依赖 Android `Context`）。原生库在对应工种初始化时按需加载，模块依赖不触发 Go/Rust 初始化。生产 Android/Kotlin 代码的后台串行与并发调度统一收口于 `QueuedWork` 与 Kotlin `Dispatchers.IO`（`bazel/lint/detekt.yml` 通过 `ForbiddenImport` 禁止私建 `HandlerThread` 或 `Executors` 线程池）。

---

## Kotlin 的分层

| 层 | 内容 |
|---|---|
| 通用框架与契约层（`framework/{foundation/jvm,binder,process,startup}`、`contracts/parcel/*`） | 承载通用 Android / JVM 基础底座（`com.github.asl.foundation` 的 `ApkServiceLoader`/`KeyStoreEnvelope`/`RuntimePermissionRegistry`/`QueuedWork`/`SystemCleaner`、`.sys` JNA NDK 互操作、`.io` `IoUtils` 与共享内存 NIO 通道及 `.uds` Rust AF_UNIX Socket）、4 套中立 Parcel 启动参数契约、`@BinderService` 协程 Binder RPC 框架、基于 `LifecycleService` 的 `BossService`/`EmployeeService`、`BossFgsController`、进程树、Room 存储、SPI 注册表与 `StartupEngine` |
| 扩展点 | `Trade`/`TradeFactory`（经密封 `TradeLaunchPolicy` 支持 `OnDemand`/`Persistent`/`SharedSingleton`），标注 `@AutoService` 并由 `ApkServiceLoader` 发现、经 Hilt 注入为 `@Singleton TradeFactoryRegistry` |
| 子系统工种层（`runtime/{core,engine,audio,bluetooth,camera,codec,display,tpm}/android`） | 9 类工种（`SentryTrade`、`ExecutorTrade`、`EngineTrade`、`AudioTrade`、`BluetoothTrade`、`CameraTrade`、`CodecTrade`、`DisplayTrade`、`TpmTrade`）及各自 `@BinderService` 接口；`runtime/engine/android` 单向消费 `runtime/core/android` 公开 `SentryControl` 契约，下游外设/媒体外挂工种与 `runtime/core/android` 互不依赖；前台客户端 `runtime/display/client/android` 独立于服务端模块 |
| 记录层（`framework/process/runtime`） | Boss 的 `EmployeeStore`/`EmployeeDao` 保存公共出生快照与 Employee 父子关系；框架不强制 Trade 依赖 `BossDatabase` |

工种专用实现放在工种类内，`EmployeeService` 只处理共同宿主逻辑，见[工种、进程树与管理链](../subsystems/process/architecture.md)。

---

## Go 的主要位置（单根 `go.mod` Monorepo）

全仓 Go 包统一归属仓库根 `go.mod`（`module github.com/Android-Subsystem-for-Linux/rosetta`，importpath 与仓库目录 1:1 映射；仅 `tools/stateify/go.mod` 独立隔离以避免与本地 gVisor fork 冲突）：

| 路径 | 内容 |
|---|---|
| `contracts/proto`（`:hosted_go`、`:gobind_ir_go`） | 跨语言 Go Protobuf 生成包（`contracts/proto/asl/hosted` 与 `contracts/proto/gobind`），见[原生绑定边界](../subsystems/ipc/native-bindings.md#protobuf-与二进制-abi-契约) |
| `framework/decorfs` | 零 gVisor 依赖的中立宿主存储与元数据引擎（`Host`/`HostFile`、256 桶锁、`AFS2`/`AFM2`、`l2s`、`Scrub` 与 `internal/statx`），见 [decorfs](../subsystems/storage/overview.md) |
| `framework/foundation/go/logcat`（含 `stdioinit`） | Go 侧写 Android `liblog` 日志缓冲的唯一包装（Sentry 的 gVisor 日志与 engine 的 dockerd 日志）；`stdioinit` 经 `init_deps` 仅注入 Android 业务 `c-shared` 库，将 stdout/stderr 与标准 `log` 重定向至 `GoLog` |
| `framework/foundation/go/proctitle` | 修改宿主 Linux 进程显示名（写 `/proc/self/task/<pid>/comm` 与栈上 `argv` 区），见[Linux 进程显示名](../subsystems/process/architecture.md#linux-进程显示名) |
| `framework/netstack/{netring,gateway}` | `netring` 跨进程共享内存虚拟网卡环与 `gateway` 容器 NAT 网关、UDP 批处理、DNS 与发布端口，见[容器网络](../subsystems/kernel/network.md) |
| `runtime/core/assets` | 容器 `/mnt/asl` 挂载路径纯常量与 `SourcePath`（零依赖、零 `embedsrcs`），供 `engine` 与 `sentry` 共用 |
| `runtime/engine/native` | 容器引擎工种（`libasl.engine.so`）：进程内 dockerd、snapshotter、differ、task 运行时、`Start`、`dev.asl.*` 能力装配、`internal/layer` 解层与 `internal/network` 扁平网桥，见[容器引擎](../subsystems/engine/overview.md) |
| `runtime/core/sentry/pkg/trades/sentry` | Sentry 工种与 `Boot` 导出入口（`libasl.core.sentry.so`），见[原生绑定边界](../subsystems/ipc/native-bindings.md) |
| `runtime/core/sentry/pkg/sentry/boot` | 容器启动装配、挂载表、图形/编解码环境变量、网络初始化（含 `hostinet` 适配）与 checkpoint/restore，见[内核能力](../subsystems/kernel/capabilities.md) |
| `runtime/core/sentry/pkg/sentry/platform/asl` | 树外原生 `platform/asl` 执行平台、共享协议区与空闲 executor 复用池，见 [asl 执行平台](../subsystems/kernel/asl-platform.md) |
| `runtime/core/sentry/pkg/sentry/extensions/` | 树外虚拟设备与加载扩展：`binfmt`、`bluetooth`、`ntsync`、`shim`、`v4l2`、`vinput`、`virtgpu`、`vtpm`、`xta64` 及公共 `internal/hostdev`（含 `DialP2pDbus`、`SeqpacketClient`、`uevent`、`AhbBroker`） |
| `runtime/core/sentry/pkg/sentry/fsimpl/decorfs` | 基于 `framework/decorfs` 的薄 gVisor VFS 适配层（`Exclusive`/`Shared` 缓存与 save/restore），见 [decorfs](../subsystems/storage/internals.md#原生-vfs-实现与-exclusive-缓存) |
| `runtime/core/sentry/pkg/hosted/{bytestream,files,host,proxy}` | 共享字节流、映射 FD 关联、NDK Binder 控制与地址空间代理，见[Executor 通道与映射文件](../subsystems/ipc/executor-channel.md) |
| `runtime/core/sentry/assets` | EROFS `Resources`/`ResourceManager` 与 `mnt_erofs` 嵌入；交付 `mnt.erofs` 单 FD，Sentry 经上游 gVisor `fsimpl/erofs` 只读挂载至 `/mnt/asl/`，见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) |

---

## KSP 的职责

```mermaid
flowchart TB
    Annotation["@EmployeeProcess(count=512, name=employee)"] --> Processor["KSP2 Service 生成器"]
    Processor --> Classes["EmployeeServiceGroup<br/>Process0…511"]
    Processor --> Index["Count / of(index)<br/>零反射组件索引"]
    Processor --> Manifest["非导出 Service 清单<br/>:employee0…511"]
```

注解只有 `count` 和 `name`，生成普通 Service 子类、进程名、零反射索引和非导出 manifest 条目（通过 `//tools/ksp2-bridge` 在 Bazel 沙箱内确定性输出）。统一组件池上限 512，所有工种共用，不预启动进程。工种注册（AutoService/ServiceLoader）与构建边界见[工种、进程树与管理链](../subsystems/process/architecture.md)。
