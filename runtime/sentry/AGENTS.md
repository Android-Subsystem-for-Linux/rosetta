# runtime/sentry 的约定

本文件是容器内核域 `runtime/sentry/{go,kotlin}/` 的模块规则，与[仓库约定](../../AGENTS.md)及[基础框架约定](../../framework/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。DBT 执行端域见 [runtime/executor/AGENTS.md](../executor/AGENTS.md)，容器引擎域见 [runtime/engine/AGENTS.md](../engine/AGENTS.md)，gVisor 分支本身的规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。

## `platform/asl` 执行平台

- `runtime/sentry/go/pkg/sentry/platform/asl` 是面向 Android Hosted 执行器（`runtime/executor/rust`）的原生 gVisor `platform.Platform` 实现，与执行端通过单一连续共享内存协议区（`contracts/abi/go/hosted`）交接映射命令、Context 分派与亲和门铃状态。轮询与休眠时长按运行时测量自适应，不写死静态长自旋。
- 共享协议布局与常量唯一定义在 `contracts/abi/go/hosted/wire.go`，由 `//tools/hosted-abi` 在编译期生成给 Rust；两侧不手写重复结构镜像。映射 FD、线程创建、进程名、优先级正向降权（`setProcessPriority`）及 procfs 压力采样句柄交接由 `contracts/aidl/executor` 的 `IExecutor` NDK Binder 承载；中断与强制终止使用由 executor 自行绑定线程/进程身份的信号 pipe。
- DBT 的代码缓存一致性与整窗 `munmap` 清理归执行端，不添加内核通知、写入协调或专用重置 RPC。
- 扩展平台与协议契约前先核对能否在现有机制或执行端内解决；确需变更时同步更新 `contracts/abi/go/hosted`、双端实现与文档。

## Sentry 角色与复用池

- `runtime/sentry/kotlin`（包 `com.github.asl.sys.sentry`）实现 `SentryService`（`TYPE = EmployeeType("sentry")`、`retainSelf = true`）、`SentryEndpoint`、`SentryHostBinderAdapter`、`SentryChildBindings` 以及内置 USB 原始设备直通控制面子包 `usb/`（`UsbHostSession`、`UsbDeviceMonitor`、`UsbPermissionCoordinator`、`UsbDeviceMapper`：仅在独立根容器声明 `dev.asl.usb=true` 时懒启，使用进程+实例唯一广播 Action 隔离多 `sentry` 权限回调，以 `ParcelFileDescriptor.fromFd` 复制内核 `usbdevfs` FD 并在 `finally` 立即关闭 `UsbDeviceConnection`，按进程内精确打开 FD 计数向 `SupervisorService` 租借/归还 `connectedDevice` FGS，并在 `BUILD.bazel` 声明 `service_fgs_types` 与 `AndroidManifest.xml` 权限/特性），消费同域 `:sentry_gobind`（`//runtime/sentry/go:libasl_sentry_ir`）、`//framework/container/kotlin:{driver,control}`、`//framework/process/api` 与 `//framework/foundation/kotlin`（含按 `dev.asl.ca-certs=true` 懒启停的 `AndroidCaCertStore` 会话），**零 `runtime/*` 兄弟模块依赖**（通过 `factories.get(EmployeeType("executor"))` 发现执行端服务，全面经 `ContainerDriverRegistry` 编排全部可选驱动并经 `HostFontImageRegistry` 透传宿主字体 EROFS 清单）。通用 Supervisor/Employee 框架与容器业务框架契约见 [framework/AGENTS.md](../../framework/AGENTS.md)。
- `engine`、`DevToolsProvider` 与 App 直接调用 `framework/container/kotlin:control` 的 `SentryControl`，Sentry 经自己的 `EmployeeHost` 创建 executor 子进程。组件选择只在 Kotlin 里做；Go/Rust 不理解 Employee 槽位。sentry 持有到 executor（含空闲 stub）的重要绑定；宿主文件系统在同一 Sentry 进程内。
- 空闲 stub 属于原 sentry，仍占 Employee 组件；清理完成的实例按并发峰值的自适应目标（`ceil(peak/2)`，下限 1、上限 8）保留，并按空闲时长（45 s / 最热 90 s）两级淘汰。组件压力与容器关闭沿现有路径回收；高频借出/归还不写 Room、不调 Binder。sentry 只保存 executor 多实例集合。
- 每个活进程只装一个固定角色，不混载、不互换。每个 Employee 只凭自己的 `EmployeeHost` 管理子进程，executor 不接收全局管理或注册 Binder，也不自注册。

## 资源

- 容器 `/mnt/asl` 挂载路径常量、`CoreImageName`、`FeatureImageName`、`Fonts*`、`SSLRunMount`/`CACertsFilePath` 与 `SourcePath` 定义在零依赖、零 `embedsrcs` 的 `framework/container/go/mountspec`（供 `runtime/engine/go` 与 `runtime/sentry/go` 共用）；`Resources` 抽象（`OpenImageFD(name string) (int, error)`）、`ResourceManager`（无条件委托 `proxy.AssetFiles`）与内存 memfd 后端 `MemoryResources`（`NewMemory`，同时实现 `Resources` 与 `proxy.AssetFiles`）由 `runtime/sentry/go/assets` 管理，零 `guest/` 依赖与零 `embedsrcs`；业务层只访问抽象，后端由入口显式注入，不按 GOOS 或构建标签切换。
- Android APK 产物的资产读取与挂载：
  - **独立无压缩 16 KiB EROFS 镜像（`ZIP_STORED` 直存 APK/Split）**：核心载荷（`guest/{glibc,init,xta64}` → `opt/{glibc,init,xta64}`）由 `//guest:core_erofs` 生成原始 16 KiB 块 EROFS 并直存为 `assets/core.erofs`；4 项外设/能力客体载荷分别由 `//guest/graphics:graphics_erofs`、`//guest/codec:codec_erofs`、`//guest/audio:audio_erofs`、`//guest/inference:inference_erofs` 生成根即内容目录的原始 EROFS 并直存为 `assets/features/{graphics,codec,audio,inference}.erofs`；App 随包字体由 `//app/fonts:fonts_erofs` 打包为 `assets/fonts.erofs` 并经 `HostFontImage` SPI 注册（全部以 ZIP `STORED` 存入 APK/Split，不二次 Zstd 封装、不生成 `.metadata`、不在 APK 内保留散装 `assets/mnt/` 目录树，也不解包到宿主目录）。
  - **`/mnt/asl` `0555` `tmpfs` 骨架 + 上游 `fsimpl/erofs` 懒挂载 + 只读系统/宿主字体与 CA 根证书投影**：Sentry 在 `boot.New` 预挂载 `core.erofs`；容器/子容器挂载命名空间在 `/mnt/asl` 挂载内部 `tmpfs`（`mode=0555`），创建 `0o555` 的 `/mnt/asl/opt`、`/mnt/asl/run` 与目标挂载点，从 `core.erofs` 只读绑定 `opt/{glibc,init,xta64}`（`--init` 等 `<dataDir>/assets/...` 只读 bind 同样直接派生子挂载），并按当前容器/子容器自身 `spec.Annotations` 经进程级缓存 `erofsMounts` 懒挂载 `features/{graphics,codec,audio,inference}.erofs`（`codec` 仅在 `r.codecActive == true` 时挂载）；当容器显式开启 `dev.asl.fonts=true` 或开启显示且未显式禁用 `dev.asl.fonts=false` 时，挂载零常驻 FD / 零拷贝 `mmap` 的只读 `fsimpl/hostfonts`（基于 NDK `<android/system_fonts.h>` `ASystemFontIterator` 直连系统与 Mainline 更新字体）至 `/mnt/asl/opt/fonts/system`，按 `HostFontImage` SPI 懒挂载宿主字体 EROFS 至 `/mnt/asl/opt/fonts/host/<id>`，生成 `0444` `/mnt/asl/opt/fonts/fonts.conf` 并为对应容器注入 `FONTCONFIG_FILE`（启用字体的容器禁用 checkpoint/restore）；当容器显式开启 `dev.asl.ca-certs=true`（独立容器与共享网络子容器均可开启，禁止 `spec.Mounts` 覆盖 `/mnt/asl/run/ssl` 的祖先或子路径）时，以共享上游 `tmpfs`（`mode=0555`、`DisableDefaultSizeLimit: true`、客体 `ReadOnly: true`，不常驻断开挂载，创建与 `UpdateCACerts` 热更新均按需建临时可写断开挂载并包装 `vfs.WithMountNamespace` 后 `.ca-certificates.crt.tmp` + `RenameAt` 原子替换后立即 `DecRef`）投影 `0444` `/mnt/asl/run/ssl/ca-certificates.crt` 并按需注入 `SSL_CERT_FILE`（不覆写用户值）。待 `spec.Mounts` 装配 `/mnt/asl/run/*` 后以 `SetMountReadOnly` 封口只读；Checkpoint 在头中写入 `asl.resource-images` 与 `asl.ca-certs`，Restore 前置校验 `dev.asl.ca-certs` 一致性与宿主机 PEM，精确按清单打开 EROFS FD 恢复核心/特征挂载引用，并在启用时原子刷新 `/mnt/asl/run/ssl/ca-certificates.crt` 为当前设备最新证书束。`decorfs` 不承载 APK 资源挂载。
  - **Sentry 进程内单 FD 交付与回退**：每张 EROFS 镜像由 `SentryService` 进程内直接持有 `ProxyAssetFds.Pool` 并经 `SentryHostBinderAdapter.openAssetFD` 委托 `framework/foundation` 的 `ProxyAssetFds.openAssetSliceFd` 按名缓存唯一原件 FD 至 `SentryService.onClose()` 退出（在 `runtime?.stop()` 与 `children.close()` 之后关闭，且跨 `onHostAttached` Supervisor 认养保持不变，消除 `:supervisor` 崩溃连带中断存活 Sentry/executor AppFuse 映射的单点故障）——AppFuse 可用且允许只读共享映射时经 `Os.pread` 直接零拷贝代理 APK 切片，否则以各资产独立作用域与 FD 切片元数据指纹校验并经 `FileChannel.transferTo` 写入跨进程安全临时文件 + 原子 `rename` 落盘至 `<cacheDir>/asset-fd/<scope>/<sliceTag>/` 持久化复用并清理旧版本目录；映射能力在 `ProxyAssetFds` 判定，Go 侧不探测。
- 非 APK（standalone）探针与测试显式提供镜像：独立 CLI 探针（`tests/hosted/hosted-tests`）自行 `go:embed` `//guest:core_erofs` 并经 `assets.NewMemory(...)` 注入 `sentry.BootWithTransport`，真实 `core.erofs` 布局与 QEMU 挂载校验归属 `tests/guest-erofs/`，`boot_test` 使用内存合成的微型 16 KiB EROFS；不保留 `ROSETTA_X64LOADER_DIR`/`os.Open` 目录入口，standalone 内存验证不能代替 Android 进程内 `ProxyAssetFds` 验证。
- Introspection XML、文本配置等外部资源保持独立文件与单一资源源目录，不手工内联，不用环境变量或宿主目录 fallback。
- 资源来源不随内存文件或角色重构改变；任何冲突立即报告并取得确认。

## VFS 缓存与内存

- 底层宿主存储与元数据布局由 `framework/decorfs/` 唯一定义（见 [framework/AGENTS.md](../../framework/AGENTS.md#存储与网络底座frameworkdecorfsnetstack)）；`runtime/sentry/go/pkg/sentry/fsimpl/decorfs` 是其薄 gVisor VFS 适配层。容器 rootfs 与 overlay 镜像层使用 `Exclusive` VFS 缓存（正/负 dentry、元数据、dirents 与 xattr，借每桶 `attrEpoch` 检测跨挂载变更）；OCI bind 挂载使用 `Shared` 重验证模式。没有独立 FileBackend、Gofer 文件进程、LISAFS 文件通道或树内可选后端回退。
- 动态 MemoryFile 直接使用普通 memfd，创建失败返回错误；没有普通文件降级、后端选择、探测或专用目录/锁/残留清理。不删除上游 pgalloc 的通用能力，也不删除独立的 Android statx/membarrier/I/O 兼容。内存以最后一个 FD/映射释放为准；不承诺只重启 Supervisor 就能全部回收。

## Go 与 Kotlin 协作

- 全仓 Go 代码收口于根 `go.mod` 单根 monorepo（仅 `tools/stateify/go.mod` 独立隔离），Go Protobuf 单源位于 `//contracts/proto:hosted_go`。`runtime/sentry/go` 产出独立 `libasl.sentry.so`（零 Moby/BuildKit/Containerd 及外设模块依赖，含零外设测试白名单；`boot/devices.go` 统一收口虚拟外设安装/sysfs/udev/checkpoint 边界，跨语言 Rust 宿主互操作测试归属 `tests/interop/`），由 `runtime/sentry/kotlin` 消费 `:sentry_gobind` 与 `//framework/gobind/kotlin`。
- `IExecutor` NDK Binder 客户端使用 `contracts/aidl/executor/` 下的唯一 `IExecutor.aidl`（`package com.github.asl.abi.executor`）经 `aidl_ndk_library`（`aidl --lang=ndk --min_sdk_version=29`）生成的 C++ `BpExecutor`，由薄 cgo C++ 桥接调用。内核与平台原生能力用 cgo 直接调用，不在 Kotlin/Java 里重写一遍再回传给 Go（日志、stdio 重定向与进程显示名统一使用 `framework/foundation/go/{logcat,proctitle}`）。
- `runtime/sentry/kotlin` 的原生交互优先使用 Android SDK 公开 API；功能需要隐藏 API 时优先使用隐藏 API；直接调用原生接口时使用已授权的 JNA（`framework/foundation/kotlin` `com.github.asl.foundation.os`）。`gobind` 与协程 Binder RPC 契约见 [framework/AGENTS.md](../../framework/AGENTS.md)。
