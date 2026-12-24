# runtime/core 的约定

本文件是核心执行域 `runtime/core/{go/{mountspec,sentry},kotlin,rust}/` 的模块规则，与[仓库约定](../../AGENTS.md)及[基础框架约定](../../framework/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。容器引擎域见 [runtime/engine/AGENTS.md](../engine/AGENTS.md)，gVisor 分支本身的规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)，Rust 执行端见 [runtime/core/rust/AGENTS.md](rust/AGENTS.md)。

## `platform/asl` 执行平台

- `runtime/core/go/sentry/pkg/sentry/platform/asl` 是面向 Android Hosted 执行器（`runtime/core/rust`）的原生 gVisor `platform.Platform` 实现，与执行端通过单一连续共享内存协议区（`contracts/abi/go/hosted`）交接映射命令、Context 分派与亲和门铃状态。轮询与休眠时长按运行时测量自适应，不写死静态长自旋。
- 共享协议布局与常量唯一定义在 `contracts/abi/go/hosted/wire.go`，由 `//tools/hosted-abi` 在编译期生成给 Rust；两侧不手写重复结构镜像。映射 FD、线程创建、进程名、优先级正向降权（`setProcessPriority`）及 procfs 压力采样句柄交接由 `contracts/aidl/executor` 的 `IExecutor` NDK Binder 承载；中断与强制终止使用由 executor 自行绑定线程/进程身份的信号 pipe。
- DBT 的代码缓存一致性与整窗 `munmap` 清理归执行端，不添加内核通知、写入协调或专用重置 RPC。
- 扩展平台与协议契约前先核对能否在现有机制或执行端内解决；确需变更时同步更新 `contracts/abi/go/hosted`、双端实现与文档。

## 核心角色与复用池

- `runtime/core/kotlin`（包 `com.github.asl.sys.core`）拆出薄契约目标 `//runtime/core/kotlin:driver_api`（`ContainerDriver`、`DriverPlan`、`FeatureNotInstalledException`、`HostFontImage` 及 R8 保留规则，仅依赖 `//contracts/parcel/process`，供各可选扩展模块实现宿主驱动 SPI 与宿主字体镜像注册），并在 `core` 实现核心 `sentry`/`executor` 角色（`SentryRole`、`ExecutorRole`、`SentryControl` 等；`SentryRole` 全面经 `ContainerDriverRegistry` 编排全部可选驱动并经 `HostFontImageRegistry` 透传宿主字体 EROFS 清单，零依赖 `contracts/parcel/{display,tpm}`）、基于 `SplitServiceCache` 的 `ContainerDriverRegistry` / `HostFontImageRegistry`（按 `splitSourceDirs` 自动刷新并在请求未安装可选功能时抛出 `FeatureNotInstalledException`），以及驻留 `:boss` 的 `AssetFileProvider`（与 `DevToolsProvider` 一样复用唯一 `:boss` FGS 生命周期以防 Android 14+ Cached App Freezer 冻结，遇到 `FileNotFoundException` 且检测到 `splitSourceDirs` 变化时以 `createPackageContext` 刷新 `assetContext` 后重试，代码与作用域与 `BossService` 严格隔离）。通用 Boss/Employee 框架、KSP2 512 槽生成、协程 Binder RPC 与基础底座规则见 [framework/AGENTS.md](../../framework/AGENTS.md)。
- `engine`、`DevToolsProvider` 与 App 直接调用 `SentryControl`，Sentry 经自己的 `EmployeeHost` 创建 executor 子进程。组件选择只在 Kotlin 里做；Go/Rust 不理解 Employee 槽位。sentry 持有到 executor（含空闲 stub）的重要绑定；宿主文件系统在同一 Sentry 进程内。
- 空闲 stub 属于原 sentry，仍占 Employee 组件；清理完成的实例按并发峰值的自适应目标（`ceil(peak/2)`，下限 1、上限 8）保留，并按空闲时长（45 s / 最热 90 s）两级淘汰。组件压力与容器关闭沿现有路径回收；高频借出/归还不写 Room、不调 Binder。sentry 只保存 executor 多实例集合。
- 每个活进程只装一个固定角色，不混载、不互换。每个 Employee 只凭自己的 `EmployeeHost` 管理子进程，executor 不接收全局管理或注册 Binder，也不自注册。

## 资源

- 容器 `/mnt/asl` 挂载路径常量、`CoreImageName`、`FeatureImageName`、`Fonts*` 与 `SourcePath` 定义在零依赖、零 `embedsrcs` 的 `runtime/core/go/mountspec`（供 `runtime/engine/go` 与 `runtime/core/go/sentry` 共用）；`Resources` 抽象（`OpenImageFD(name string) (int, error)`）、`ResourceManager`（无条件委托 `proxy.AssetFiles`）与内存 memfd 后端 `MemoryResources`（`NewMemory`，同时实现 `Resources` 与 `proxy.AssetFiles`）由 `runtime/core/go/sentry/assets` 管理，零 `guest/` 依赖与零 `embedsrcs`；业务层只访问抽象，后端由入口显式注入，不按 GOOS 或构建标签切换。
- Android APK 产物的资产读取与挂载：
  - **独立无压缩 16 KiB EROFS 镜像（`ZIP_STORED` 直存 APK/Split）**：核心载荷（`guest/{glibc,init,xta64}` → `opt/{glibc,init,xta64}`）由 `//guest:core_erofs` 生成原始 16 KiB 块 EROFS 并直存为 `assets/core.erofs`；4 项外设/能力客体载荷分别由 `//guest/graphics:display_erofs`、`//guest/codec:codec_erofs`、`//guest/audio:audio_erofs`、`//guest/inference:inference_erofs` 生成根即内容目录的原始 EROFS 并直存为 `assets/features/{display,codec,audio,inference}.erofs`；App 随包字体由 `//app/fonts:fonts_erofs` 打包为 `assets/fonts.erofs` 并经 `HostFontImage` SPI 注册（全部以 ZIP `STORED` 存入 APK/Split，不二次 Zstd 封装、不生成 `.metadata`、不在 APK 内保留散装 `assets/mnt/` 目录树，也不解包到宿主目录）。
  - **`/mnt/asl` `0555` `tmpfs` 骨架 + 上游 `fsimpl/erofs` 懒挂载 + 只读系统/宿主字体共享**：Sentry 在 `boot.New` 预挂载 `core.erofs`；容器/子容器挂载命名空间在 `/mnt/asl` 挂载内部 `tmpfs`（`mode=0555`），创建 `0o555` 的 `/mnt/asl/opt`、`/mnt/asl/run` 与目标挂载点，从 `core.erofs` 只读绑定 `opt/{glibc,init,xta64}`（`--init` 等 `<dataDir>/assets/...` 只读 bind 同样直接派生子挂载），并按当前容器/子容器自身 `spec.Annotations` 经进程级缓存 `erofsMounts` 懒挂载 `features/{display,codec,audio,inference}.erofs`（`codec` 仅在 `r.codecActive == true` 时挂载）；当容器显式开启 `dev.asl.fonts=true` 或开启显示且未显式禁用 `dev.asl.fonts=false` 时，挂载零常驻 FD / 零拷贝 `mmap` 的只读 `fsimpl/hostfonts`（基于 NDK `<android/system_fonts.h>` `ASystemFontIterator` 直连系统与 Mainline 更新字体）至 `/mnt/asl/opt/fonts/system`，按 `HostFontImage` SPI 懒挂载宿主字体 EROFS 至 `/mnt/asl/opt/fonts/host/<id>`，生成 `0444` `/mnt/asl/opt/fonts/fonts.conf` 并为对应容器注入 `FONTCONFIG_FILE`（启用字体的容器禁用 checkpoint/restore）。待 `spec.Mounts` 装配 `/mnt/asl/run/*` 后以 `SetMountReadOnly` 封口只读；Checkpoint 在头中写入 `asl.resource-images` 供 Restore 精确按名打开 FD 并恢复核心/特征挂载引用。`decorfs` 不承载 APK 资源挂载。
  - **单 FD 交付与回退**：每张 EROFS 镜像由 `runtime/core/kotlin` 驻留 `:boss` 进程的 `AssetFileProvider`（非导出 `ContentProvider.openFile`）按逻辑名直接打开 APK 内无压缩 `AssetFileDescriptor`，复用 `framework/foundation` 的 `ProxyAssetFds` 按名缓存唯一原件 FD 至进程退出并对外交付副本——AppFuse 可用且允许只读共享映射时经 `Os.pread` 直接零拷贝代理 APK 切片，否则以安装 APK（含 split APK）元数据指纹校验并经跨进程安全临时文件 + 原子 `rename` 落盘至 `<cacheDir>/asset-fd/<apkTag>/` 持久化复用并清理旧版本目录；映射能力在 `AssetFileProvider` 判定，Go 侧不探测。
- 非 APK（standalone）探针与测试显式提供镜像：独立 CLI 探针（`tests/hosted/hosted-tests`）自行 `go:embed` `//guest:core_erofs` 并经 `assets.NewMemory(...)` 注入 `sentry.BootWithTransport`，真实 `core.erofs` 布局与 QEMU 挂载校验归属 `tests/guest-erofs/`，`boot_test` 使用内存合成的微型 16 KiB EROFS；不保留 `ROSETTA_X64LOADER_DIR`/`os.Open` 目录入口，standalone 内存验证不能代替 APK `AssetFileProvider` 验证。
- Introspection XML、文本配置等外部资源保持独立文件与单一资源源目录，不手工内联，不用环境变量或宿主目录 fallback。
- 资源来源不随内存文件或角色重构改变；任何冲突立即报告并取得确认。

## VFS 缓存与内存

- 底层宿主存储与元数据布局由 `framework/decorfs/` 唯一定义（见 [framework/AGENTS.md](../../framework/AGENTS.md#存储与网络底座frameworkdecorfsnetstack)）；`runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs` 是其薄 gVisor VFS 适配层。容器 rootfs 与 overlay 镜像层使用 `Exclusive` VFS 缓存（正/负 dentry、元数据、dirents 与 xattr，借每桶 `attrEpoch` 检测跨挂载变更）；OCI bind 挂载使用 `Shared` 重验证模式。没有独立 FileBackend、Gofer 文件进程、LISAFS 文件通道或树内可选后端回退。
- 动态 MemoryFile 直接使用普通 memfd，创建失败返回错误；没有普通文件降级、后端选择、探测或专用目录/锁/残留清理。不删除上游 pgalloc 的通用能力，也不删除独立的 Android statx/membarrier/I/O 兼容。内存以最后一个 FD/映射释放为准；不承诺只重启 Boss 就能全部回收。

## Go 与 Kotlin 协作

- 全仓 Go 代码收口于根 `go.mod` 单根 monorepo（仅 `tools/stateify/go.mod` 独立隔离），Go Protobuf 单源位于 `//contracts/proto:hosted_go`。核心执行层由 `runtime/core/go/mountspec`（纯路径常量）、`runtime/core/go/sentry`（容器内核角色，产出 `libasl.core.sentry.so`，零 Moby/BuildKit/Containerd 及外设模块依赖，含零外设测试白名单；`boot/devices.go` 统一收口虚拟外设安装/sysfs/udev/checkpoint 边界，跨语言 Rust 宿主互操作测试归属 `tests/interop/`）、`runtime/core/rust`（Rust 执行端，产出 `libasl.core.shim.so`）与 `runtime/core/kotlin`（消费 `:sentry_gobind`、`:shim_uniffi` 与 `//framework/gobind/kotlin` 的纯 Kotlin Android 壳）对称构成。
- `IExecutor` NDK Binder 客户端使用 `contracts/aidl/executor/` 下的唯一 `IExecutor.aidl`（`package com.github.asl.abi.executor`）经 `aidl_ndk_library`（`aidl --lang=ndk --min_sdk_version=29`）生成的 C++ `BpExecutor`，由薄 cgo C++ 桥接调用。内核与平台原生能力用 cgo 直接调用，不在 Kotlin/Java 里重写一遍再回传给 Go（日志、stdio 重定向与进程显示名统一使用 `framework/foundation/go/{logcat,proctitle}`）。
- `runtime/core/kotlin` 的原生交互优先使用 Android SDK 公开 API；功能需要隐藏 API 时优先使用隐藏 API；直接调用原生接口时使用已授权的 JNA（`framework/foundation/kotlin` `com.github.asl.foundation.os`）。`gobind` 与协程 Binder RPC 契约见 [framework/AGENTS.md](../../framework/AGENTS.md)。
