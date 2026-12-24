# 运行期资产、`/mnt/asl/` 与 rootfs

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [decorfs](../decorfs/overview.md) · [映射文件](../ipc/executor-channel.md#映射文件协议与闲置缓存) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/container/go/mountspec/` · `framework/container/kotlin/` · `runtime/sentry/go/assets/` · `runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/go/pkg/sentry/fsimpl/hostfonts/` · `runtime/sentry/kotlin/` · `framework/foundation/` · `guest/` · `app/fonts/` · `tools/erofs-packer/`

**容器内看见的文件系统由调用方提供的 rootfs、随 APK/Split 打包的只读运行期 EROFS 镜像（`assets/core.erofs`、`assets/fonts.erofs` 与 `assets/features/{display,codec,audio,inference}.erofs` → `/mnt/asl/`）、可选只读系统字体投影（`fsimpl/hostfonts` → `/mnt/asl/opt/fonts/system`）以及可选只读 CA 根证书投影（`tmpfs` → `/mnt/asl/run/ssl/ca-certificates.crt`）组成：运行时不为普通程序内置安装逻辑，全部只读镜像均由 Bazel 在构建期按职责打包为确定性无压缩 16 KiB 块 EROFS（`ZIP_STORED` 直存 APK/Split，零二次解压），运行期由 `SentryRole` 进程内直接经 `ProxyAssetFds.Pool` 与 `ProxyAssetFds.openAssetSliceFd`（AppFuse `Os.pread` 优先 + 跨进程安全缓存副本回退）交付偏移 0 共享 FD（不依赖 `:boss` 进程存活），并由未修改上游 gVisor `fsimpl/erofs` 按容器能力懒挂入 `/mnt/asl/` `0555` 只读骨架；宿主 Android 侧亦可经通用 `ErofsArchive` 直接消费同源 `assets/fonts.erofs`。**

1. **调用方提供的 rootfs**：由 App、容器引擎（OCI 镜像层）或测试工具显式准备；Sentry 不安装软件、不识别示例目录，也不为普通程序提供专用接口。
2. **随 APK/Split 打包的只读运行期 EROFS 镜像（`assets/core.erofs`、`assets/fonts.erofs` 与 `assets/features/{display,codec,audio,inference}.erofs` → `/mnt/asl/`）**：核心镜像提供客体初始化程序、私有 glibc 与 `xta64` 兼容层；四张独立特征镜像分别承载图形与桌面载荷、VA-API 硬编解码驱动、音频客户端配置模板及推理服务客体上下文指南；随包字体镜像 `assets/fonts.erofs` 同时服务宿主 Compose/WebView 与开启字体共享的容器。另有平级的 APK 资产（`assets/host/devtools`、`assets/ui-image.{tar,json}`、`assets/grpcjsb/bootstrap.js`、`assets/dashboard/shell_bridge.js` 与 `assets/licenses/`）供宿主机工具与 App UI 使用，不进入容器 `/mnt/asl/`。

---

## rootfs 是执行输入

```mermaid
flowchart TB
    Provider["调用方 / 容器引擎 / 测试夹具"] --> Root["已准备的 rootfs 目录或镜像层"]
    Root --> OCI["OCI root.path 或 SentryArguments.rootfs"]
    OCI --> DecorFS["Sentry / decorfs：固定宿主源"]
    DecorFS --> VFS["Sentry：guest VFS"]
    VFS --> ELF["标准 execve / ELF 装载"]
    ELF --> DBT["执行端：翻译并执行"]
```

| 层次 | 职责 |
|---|---|
| App / 调用方 | 选择或自行准备 rootfs、程序及参数；容器引擎用镜像层组成 rootfs |
| 测试工具 | 在启动前显式提供 Linux 测试件和夹具（例如 `ConsoleRootfsTest` 与 gVisor 上游测试工具使用构建期拉取的 `@guest_busybox`，正式 APK 不自带 BusyBox） |
| Sentry / decorfs | 使用通用 OCI root/bind；不根据路径安装、补齐或覆盖程序 |
| Sentry / VFS | 执行普通 guest 文件操作、权限与 ELF 装载；不识别程序的来源 |

### 分层 rootfs

容器引擎等调用方通过 `SentryArguments.rootfs`（格式同 containerd `CreateTaskRequest.rootfs`）传递镜像层挂载列表；非空时 OCI spec 的 `root.path` 不使用。因宿主无 `mount(2)` 权限，overlay 在 Sentry 内由 gVisor overlay 组装，每层都是普通的 decorfs 挂载：

| 挂载 | 组装方式 |
|---|---|
| `overlay`（`lowerdir=上层:…:底层`、可选 `upperdir=`、`workdir=`） | `upperdir` 为可写层，`lowerdir` 依次为只读层；无 `upperdir` 时整根只读。`workdir`/`index`/`userxattr` 无作用，其余未知选项报错 |
| `bind`（`ro`/`rw`/`rbind`） | 单个层目录直接作根 |

- **dentry 缓存**：overlay 保留 4096 个无引用 dentry（[`MaxCachedDentries`](../../development/forks.md#gvisor-补丁系列)），因为下层为不可变镜像快照、上层归本容器独占（配合 `decorfs` `Exclusive` 缓存消除跨层重复回源，详见[文件系统性能](../../results/filesystem.md)）。每个缓存 dentry 在命中该名字的每一层固定一个 decorfs dentry 与宿主 FD（Sentry `RLIMIT_NOFILE = 32768`）。
- **OCI whiteout**：App UID 无法创建 Linux overlayfs 用的 `0:0` 字符设备，删除 `X` 记为空普通文件 `.wh.X`，由启用 [`OCIWhiteouts`](../../development/forks.md#gvisor-补丁系列) 的 gVisor overlay 解释；不透明目录是 decorfs 属性表中的 `trusted.overlay.opaque`。
- **init 启动语义**：两种 rootfs 均与上游 runsc 一致：init 工作目录不存在时以 `0755` 创建，再按 `root.readonly` 设为只读；`process.args[0]` 不含 `/` 时按 `process.env` 的 `PATH` 查找。

---

## 多 EROFS 镜像与 `/mnt/asl/` `0555` 动态只读骨架

构建期由通用规则 `erofs_image`（`bazel/rules/erofs_image.bzl`）调用 `//tools/erofs-packer`（基于官方纯 Go 库 `github.com/erofs/go-erofs`），将只读静态载荷打包为确定性、无压缩、**16 KiB 块大小**（`blkszbits = 14`，兼容 4 KiB 与 16 KiB 页 Android 设备）的独立 EROFS 镜像并以 ZIP `STORED` 直接存入 APK/Split `assets/*.erofs`：POSIX 权限位（目录 `0555`、显式可执行文件 `0555`、其余普通文件 `0444`）与真实符号链接（`S_IFLNK | 0777`）原生编码在 EROFS inode 中，无需 `.metadata` 约定文件、二次解压或宿主全量解包；运行期挂载点 `/mnt/asl/{opt,run}` 由 Sentry 内部 `0555` `tmpfs` 骨架动态创建并在装配完成后封口为只读。

```mermaid
flowchart TB
    Core["guest/{glibc,xta64,init}<br/>erofs_layer"] --> CoreImg["//guest:core_erofs<br/>assets/core.erofs（16 KiB EROFS · ZIP_STORED）"]
    Disp["guest/graphics:payload"] --> DispImg["//guest/graphics:display_erofs<br/>assets/features/display.erofs"]
    Codec["guest/codec:payload"] --> CodecImg["//guest/codec:codec_erofs<br/>assets/features/codec.erofs"]
    Audio["guest/audio:payload"] --> AudioImg["//guest/audio:audio_erofs<br/>assets/features/audio.erofs"]
    Inf["guest/inference:payload"] --> InfImg["//guest/inference:inference_erofs<br/>assets/features/inference.erofs"]
    Fonts["app/fonts（HarmonyOS Sans + JetBrains Mono + conf.d）"] --> FontsImg["//app/fonts:fonts_erofs<br/>assets/fonts.erofs（HostFontImage SPI）"]
    CoreImg & DispImg & CodecImg & AudioImg & InfImg & FontsImg --> R["Resources.OpenImageFD(name)<br/>SentryRole 进程内 ProxyAssetFds.Pool 按名交付偏移 0 单一 FD"]
    FontsImg -->|"宿主通用 EROFS 读取器"| HostUI["framework/foundation ErofsArchive（erofs-rs）<br/>Compose Font(fileDescriptor) + WebView /__rosetta_fonts/"]
    CoreImg --> Embed["standalone（tests/hosted/hosted-tests）<br/>自行 go:embed core.erofs -> assets.NewMemory"]
    Embed --> R
    R --> EROFS["Sentry 未修改上游 fsimpl/erofs<br/>进程级 erofsMounts 缓存（按镜像独立 UniqueID）"]
    SysFonts["Android NDK ASystemFontIterator<br/>fsimpl/hostfonts（零常驻 FD · 零拷贝 mmap）"] -->|"按 dev.asl.fonts / display 懒挂"| OptFonts["/mnt/asl/opt/fonts/{system,host/bundled,fonts.conf}"]
    EROFS -->|"核心三层只读子挂载"| Skel["容器 /mnt/asl/（内部 0555 tmpfs 骨架）<br/>opt/{glibc,init,xta64}"]
    EROFS -->|"按当前容器/子容器能力懒挂"| OptFeat["/mnt/asl/opt/{graphics,codec,audio,inference}"]
    EROFS -->|"HostFontImage SPI 懒挂"| OptFonts
    EROFS -->|"opt/init/tini 只读 bind"| B["容器 /sbin/docker-init"]
    CAStore["Android KeyStore('AndroidCAStore')<br/>AndroidCaCertStore + ACTION_TRUST_STORE_CHANGED"] -->|"按 dev.asl.ca-certs=true 挂只读 tmpfs · 原子热更新"| RunSSL["容器 /mnt/asl/run/ssl/ca-certificates.crt (0444)"]
    Host["宿主 Audio / Display / Inference<br/>socket + 可写 tmpfs"] -->|"spec.Mounts 装配后 SetMountReadOnly 封口"| Run["容器 /mnt/asl/run/{pulse,display,inference,xdg}"]
```

### 客体载荷与共享字体镜像清单

原始核心镜像 `//guest:core_erofs` 同时供 APK 与 standalone 探针唯一同源消费；4 张独立特征镜像以内容目录为根（无 `opt/*` 外壳），按需直接挂至 `/mnt/asl/opt/<target>`；宿主随包字体镜像 `//app/fonts:fonts_erofs` 通过框架中立 `HostFontImage` SPI 注册并由宿主 UI 与客体容器同源消费：

| 资产路径与构建目标 | 容器挂载点 | 来源模块与内容职责 |
|---|---|---|
| `assets/core.erofs`（`//guest:core_erofs`） | `/mnt/asl/opt/{init,glibc,xta64}` | 始终预挂：`//guest/init:payload`（经 SHA-256 校验的静态 ARM64 `krallin/tini`，`--init` 只读 bind 到 `/sbin/docker-init`）、`//guest/glibc:payload`（私有 AArch64 glibc/`ld-linux-aarch64.so.1`/`libgcc_s.so.1`）与 `//guest/xta64:payload`（`boot` 与 Box64 配置） |
| `assets/features/display.erofs`（`//guest/graphics:display_erofs`） | `/mnt/asl/opt/graphics` | 启用 `dev.asl.display=true` 或 `dev.asl.virtgpu.socket` 时懒挂：`bin/`（`asl-guest-agent`、`asl-desktop-session`）、`lib/`、`lib/private/`（`libasl.graphics.{egl,gbm,vulkan}.so`/gfxstream/MobileGlues）、`lib/zink/`（Mesa Zink）、`lib/xta64/`、`share/` 与 Vulkan ICD JSON，见[客体渲染栈](../display/rendering.md) |
| `assets/features/codec.erofs`（`//guest/codec:codec_erofs`） | `/mnt/asl/opt/codec` | 当且仅当 `r.codecActive == true` 时懒挂：独立客体 VA-API 硬件编解码驱动 `lib/dri/libasl.codec.vaapi.so` 及 `libva` 符号链接 `lib/dri/asl_drv_video.so`（支持 `/dev/video32` 硬解与 `/dev/video33` 硬编），见[硬件视频编解码](../media/codec.md) |
| `assets/features/audio.erofs`（`//guest/audio:audio_erofs`） | `/mnt/asl/opt/audio` | 容器或子容器声明 `dev.asl.audio=true` 时懒挂：ALSA 与 PipeWire 客户端只读配置模板 |
| `assets/features/inference.erofs`（`//guest/inference:inference_erofs`） | `/mnt/asl/opt/inference` | 容器声明 `dev.asl.inference=true` 时懒挂：面向容器内 LLM 代理与开发者的 KServe v2 推理接入指南 `README.md`，见[宿主加速推理子系统](../inference/overview.md) |
| `assets/fonts.erofs`（`//app/fonts:fonts_erofs`） | `/mnt/asl/opt/fonts/host/bundled` | 启用 `dev.asl.fonts=true`（或开启显示且未设 `dev.asl.fonts=false`）时按 `HostFontImage` SPI 懒挂：`harmonyos-sans/`（6 字重）、`jetbrains-mono/JetBrainsMono-Variable.ttf` 与 `conf.d/60-asl-host-fonts.conf`；同源供宿主 Compose/WebView 经 `ErofsArchive` 读取 |

### `Resources` 接口、AppFuse 切片代理单 FD 交付与回退

容器 `/mnt/asl` 挂载路径常量、`CoreImageName`、`FeatureImageName(name)`、`Fonts*`、`SSLRunMount`/`CACertsFilePath` 与 `SourcePath` 独立定义于零依赖、零 `embedsrcs` 的 `framework/container/go/mountspec`（供 `runtime/engine/go` 与 `runtime/sentry/go` 共用）；`runtime/sentry/go/assets`（同样零 `guest/` 依赖、零 `embedsrcs`）负责多 EROFS `Resources`/`ResourceManager`（无条件委托 `proxy.AssetFiles`）与内存后端 `MemoryResources`（`NewMemory`），对外暴露 `OpenImageFD(name string) (int, error)`，按逻辑镜像名向 Sentry 交付偏移从 0 开始、可读且可共享映射的未压缩 EROFS 文件描述符（调用方接管所有权，随后由 `boot.mountResourceImage` 移交未修改上游 `fsimpl/erofs`）：

```mermaid
sequenceDiagram
    participant S as Sentry / boot (Go)
    participant H as SentryHostBinderAdapter / ProxyAssetFds.Pool (同进程)
    participant K as Android 内核
    participant E as executor
    S->>H: 启动内核打开 core.erofs，容器按需懒打开 features/*.erofs / fonts.erofs
    opt 该镜像首次打开
        H->>H: 经 ProcessContext.openAssetFd 打开切片（按指纹单槽缓存，未命中时刷新重试一次）
        H->>K: 经 ProxyAssetFds.openAssetSliceFd 注册只读 AppFuse 代理（QueuedWork.handler + Os.pread）
        K-->>H: 原始 proxy FD（偏移 0）
        H->>K: PROT_READ + MAP_SHARED 试映射一页并解除
        alt 映射成功
            Note over H: 经 SentryRole 持有的 ProxyAssetFds.Pool 缓存至 SentryRole.close() 并回收 cache/asset-fd/<scope>/
        else AppFuse 不可用或拒绝映射
            H->>H: 按 FD 切片元数据指纹校验 cacheDir/asset-fd/<scope>/<sliceTag>/<scope>.asset，不一致则 FileChannel.transferTo 写入临时文件 + 原子 rename 并清旧
            Note over H: 复用持久化缓存文件只读 FD
        end
    end
    H-->>S: dup 后 detachFd 移交 Go（零跨进程 ContentProvider IPC）
    S->>S: VFS.MountDisconnected(erofs, ifd=fd, UniqueID=name)
    S->>E: 映射容器内 /mnt/asl/* ELF/SO 时捐出对应 EROFS 镜像 FD
    E->>K: 直接按镜像内偏移 mmap（命中内核 FUSE page cache 后零额外拷贝）
```

- **`ProxyAssetFds` 共享底座、进程内资产池与 Split 热刷新**：`framework/foundation/kotlin` 的 `ProxyAssetFds` 统一提供单飞共享 FD 池（`Pool`）、经 `ProcessContext.openAssetFd`（零热路径 PM IPC、按指纹单槽缓存与未命中刷新重试）打开切片的 `openAssetSliceFd` 与底层 `openMappableProxyFd`（同时服务 `SentryRole`、`ErofsArchive` 与 `ZstdBundles`）：优先以 `StorageManager.openProxyFileDescriptor`（复用进程共享 `QueuedWork.handler`）在偏移 0 暴露只读代理 FD，按需试映射一页（`SentryRole` 要求 `MAP_SHARED`，`ErofsArchive` 仅需 `MAP_PRIVATE`）；若 `StorageManager` 不可用或试映射失败（`EACCES`/`EPERM`/`ENODEV`/`EOPNOTSUPP`/`ENOSYS`），则按作用域与 FD 切片元数据指纹及精确长度校验 `<cacheDir>/<cacheSubdir>/<scope>/<sliceTag>/<sha256(key)>.asset`，未命中时经 `FileChannel.transferTo`（APK 切片）或 `extractToFd`（EROFS 条目）写入跨进程唯一 `File.createTempFile` 并原子 `Files.move(ATOMIC_MOVE, REPLACE_EXISTING)` 落盘同时清扫同作用域旧版本目录。`SentryRole` 进程内直接持有 `ProxyAssetFds.Pool`（跨 `attachHost` Boss 认养保持不变，在 `SentryRole.close()` 的 `runtime?.stop()` 与 `children.close()` 之后释放），使本容器的 Sentry 及其全部 executor 共享同一内核 inode 与页缓存，且 `:boss` 崩溃重启绝不导致存活容器的 AppFuse 映射报 `EIO`/`SIGBUS`。
- **通用宿主侧 EROFS 读取器（`ErofsArchive`）**：`framework/foundation/rust/jni` 基于纯 Rust `erofs-rs 0.3.0`（零 `unsafe`）在无锁 `pread` FD 切片（`FdSliceImage`）上提供 `NativeErofsArchive`，兼容非 16 KiB 页对齐的 APK `ZIP_STORED` 切片；Kotlin 侧 `ErofsArchive` 提供 `openEntryStream(path)`（WebView 流式读取）以及复用 `ProxyAssetFds` 的 `getSharedEntryFd(path)` / `dupEntryFd(path)`（偏移 0 可 `MAP_PRIVATE` 映射的 `ParcelFileDescriptor`，供 Compose `Font(fileDescriptor = ...)` 等原生 FD 消费方直接使用）。
- **零补丁上游 EROFS 懒挂载与骨架封口**：`boot.New` 以 `ifd=<fd>` 与唯一 `checkpoint.ResourceID{ContainerName: "asl", Path: imageName}` 预挂 `core.erofs`；`Runtime` 持有 `resources` 与受 `r.mu` 保护的进程级缓存 `erofsMounts map[string]*vfs.Mount`（`Close()` 逐一 `DecRef`）。构建容器/子容器挂载命名空间时，在 `/mnt/asl` 挂内部 `tmpfs`（`mode=0555`），以 `0o555` 建 `/mnt/asl/opt`、`/mnt/asl/run` 与挂载点，只读绑定 `core.erofs` 内 `opt/{glibc,init,xta64}`（OCI `ro` `bind` 落在 `<dataDir>/assets/...` 如 `--init` 同样直接派生只读子挂载），并按当前容器/子容器自身 `spec.Annotations` 懒挂特征镜像与共享字体；待 `spec.Mounts` 装配 `/mnt/asl/run/*` 后调用 `SetMountReadOnly(aslRootMnt, true)` 封口只读（子挂载如可写 `/mnt/asl/run/xdg` 不受影响）。
- **standalone / 测试模式**：调用方自行提供字节切片并经 `assets.NewMemory(images)` 写入匿名 memfd（同时实现 `Resources` 与 `proxy.AssetFiles`）：`tests/hosted/hosted-tests` 自行 `go:embed` `//guest:core_erofs` 注入 `sentry.BootWithTransport`，`tests/guest-erofs` 负责真实 `core.erofs` 宿主布局与 QEMU 挂载校验，`boot_test` 使用内存合成的微型 16 KiB EROFS。
- **子系统覆盖挂载**：容器启用音频（`dev.asl.audio=true`）或显示（`dev.asl.display=true`）时，引擎在 `/mnt/asl/run/{pulse,display,xdg}` 上挂载宿主 socket 与可写 `tmpfs`（在骨架封口前完成挂载点创建与连接）。具体协议与客户端配置见[音频子系统](../media/audio.md)与[显示架构](../display/architecture.md)。
- **多 EROFS checkpoint 兼容**：每张挂载的 EROFS 以各自 `imageName` 作为 `InternalFilesystemOptions.UniqueID` 参与状态保存；`Checkpoint()` 在 statefile 头写入排序后的 `asl.resource-images` 清单，`boot.Restore` 精确按该清单调用 `resources.OpenImageFD(name)` 填入 `vfs.CtxRestoreFilesystemFDMap`（防缺失 panic、防多开泄漏），并保留 `r.resources` 与从 `/mnt/asl/opt/*` 恢复 `r.coreSubmounts`/`r.erofsMounts`，确保恢复后的 `--init` `bindResource`、子容器创建与再次 checkpoint 正常工作。启用 `dev.asl.fonts`（或曾为子容器挂载共享字体）的容器明确拒绝 checkpoint/restore。

---

## 系统与宿主字体只读共享

当容器声明 `dev.asl.fonts=true`（或启用 `dev.asl.display=true` / `dev.asl.virtgpu.socket` 且未显式设置 `dev.asl.fonts=false`，共享网络子容器亦可独立开关）时，Sentry 在 `/mnt/asl/opt/fonts` 下只读挂载 Android 系统字体与宿主注册的字体 EROFS，并为该容器进程注入 `FONTCONFIG_FILE=/mnt/asl/opt/fonts/fonts.conf`（不覆盖调用方已设置的 `FONTCONFIG_FILE`）：

- **Android 系统与动态更新字体（`/mnt/asl/opt/fonts/system`）**：Sentry 在 Android 侧直接经 NDK `<android/system_fonts.h>`（`ASystemFontIterator`，API 29+，链接 `-landroid`）枚举可读常规字体文件（同时覆盖 `/system/fonts` 与 Android 12+ `/data/fonts/files` 动态更新字体，不扫描不可遍历的 `0771` 父目录），按 `(dev, ino)` 去重、优先让 `/data/fonts/files/` 保留无后缀规范基名，并对同名不同文件附带确定性短 SHA-256 后缀。文件系统由薄只读 `runtime/sentry/go/pkg/sentry/fsimpl/hostfonts`（基于 `kernfs`，标注 `+stateify savable`）承载，进程内单挂载复用、**零常驻宿主 FD**（打开时按需 `open(O_RDONLY)`，映射经 `vfs.GenericConfigureMMap` + `fsutil.MmapFileRefs` 零拷贝直通宿主页缓存，所有 FD 与 VMA 释放后立即关闭宿主 FD）。
- **宿主随包字体（`/mnt/asl/opt/fonts/host/<id>`）**：框架不硬编码任何 App 字体资产，而是由 `//framework/container/kotlin:driver`（包 `com.github.asl.container`）定义 `HostFontImage` SPI（`id` + `imageName`）；`SentryRole` 经 `HostFontImageRegistry`（`SplitServiceCache`）发现全部提供者并透传给 `Sentry.Boot`，由 Sentry 复用 `ensureErofsMountLocked` 按需懒挂。Rosetta App 在 `app/base` 通过 `@AutoService(HostFontImage::class)` 注册 `RosettaFontImage(id = "bundled", imageName = "fonts.erofs")`，将 `HarmonyOS Sans SC`（6 字重）、`JetBrains Mono Variable` 与 `conf.d/60-asl-host-fonts.conf` 挂入 `/mnt/asl/opt/fonts/host/bundled`。
- **动态 `fonts.conf`（`/mnt/asl/opt/fonts/fonts.conf`，`0444` 只读）**：Sentry 根据实际挂载的系统与宿主目录动态生成 fontconfig 配置（`<include ignore_missing="yes">/etc/fonts/fonts.conf</include>` 保留容器自有字体、加入各 `/mnt/asl/opt/fonts/host/<id>` 及其 `conf.d`、按需加入 `/mnt/asl/opt/fonts/system` 并附带 `<cachedir prefix="xdg">fontconfig</cachedir>` 与 `<cachedir>/tmp/fontconfig-cache</cachedir>` 兼容只读根文件系统）。

---

## 系统与用户 CA 根证书只读同步

当容器显式声明 `dev.asl.ca-certs=true`（缺省 `false`，独立容器与共享网络子容器均可独立开关；非法值在 `engine`、`SentryRole` 与 `boot` 均立即报错，启用时同时禁止 OCI `spec.Mounts` 覆盖 `/mnt/asl/run/ssl` 的任一祖先目录或子路径）时，Sentry 将宿主机 Android 信任库投影到 `/mnt/asl/run/ssl/ca-certificates.crt` 并自动注入 `SSL_CERT_FILE=/mnt/asl/run/ssl/ca-certificates.crt`（不覆写调用方已设置的 `SSL_CERT_FILE`）：

- **零权限证书采集（`AndroidCaCertStore`）**：`framework/foundation/kotlin` 的 `AndroidCaCertStore` 通过公开 SDK `KeyStore.getInstance("AndroidCAStore")` 读取全部可信 X.509 根证书，自动覆盖 Android 10–13 `/system/etc/security/cacerts`、Android 14+ Conscrypt APEX `/apex/com.android.conscrypt/cacerts`、自动排除系统设置中已停用的系统 CA，并包含用户手动安装的企业/代理/VPN 根证书。证书去重并确定性排序，输出 RFC 7468 纯 LF PEM；坏条目记录警告跳过，有效证书数为 0 时报错。
- **只读共享 `tmpfs` 与 POSIX 原子热更新**：Sentry 使用未修改上游 gVisor `tmpfs`（`mode=0555`、`DisableDefaultSizeLimit: true`，客体 `ReadOnly: true` 挂载使含 guest uid 0 在内的所有写/删/改名均返回 `EROFS`）承载 `/mnt/asl/run/ssl`，同一 Sentry 内所有启用 `dev.asl.ca-certs=true` 的主/子容器共享同一 `tmpfs` 实例（零宿主文件、零宿主 FD、完整支持 Checkpoint/Restore）。`SentryRole` 按需懒打开 `AndroidCaCertStore.Session`（先在 `QueuedWork.handler` 上以 `RECEIVER_NOT_EXPORTED` 注册受保护系统广播 `KeyChain.ACTION_TRUST_STORE_CHANGED`，再于 `Dispatchers.IO` 读取首包），trust store 变更时通过 `Channel(CONFLATED)` 合并事件、比对 SHA-256 去重后经 `Sentry.UpdateCACerts` 通知内核；内核按需建立临时可写断开挂载（操作完毕立即 `DecRef`，不常驻游离引用），写入 `0444` 临时文件 `.ca-certificates.crt.tmp` 后 `RenameAt` 原子替换 `ca-certificates.crt`——已打开的旧 FD 保持旧 inode 快照读完不撕裂，新 `open()` 立即生效。
- **`SSL_CERT_FILE` 生态覆盖与需额外配置的工具**：
  - **直接生效**：OpenSSL 系工具与库（`curl`、`apk`、`wget`、链接 OpenSSL 的 `git`）、Go `crypto/x509`、Rust `openssl` / `rustls-native-certs`、Python 标准库 `ssl`（及启用 `truststore` 的 `pip`）。
  - **需显式指向 `/mnt/asl/run/ssl/ca-certificates.crt`**：Debian `apt`（GnuTLS，配置 `Acquire::https::CaInfo`）、默认使用内置 `certifi` 的 Python `requests` / 旧版 `pip`（设 `REQUESTS_CA_BUNDLE` / `PIP_CERT`）、GnuTLS 编译的 `git`（设 `GIT_SSL_CAINFO` 或 `http.sslCAInfo`）、旧版 Node.js（设 `NODE_EXTRA_CA_CERTS`）以及 Java/NSS truststore。

---

## 宿主工具资产与 UI 字体

- **`assets/host/devtools`**：与 `core.erofs` 平级的宿主工具，包含单一双架构（`x86_64` + `aarch64`）跨平台 Fat APE 可执行文件（由 `//devtools/python/cli:devtools` 基于 `cosmo-python` 重打包，ZIP `STORED` 不二次压缩打入可选 `split_devtools` 与全量单包，基础 `base.apk` 禁含 `host/` 资产，不进入 EROFS 镜像、`go:embed` 或容器 `/mnt/asl/`）。
- **`assets/fonts.erofs`**：由 `//app/fonts:fonts_erofs` 生成的无压缩 16 KiB EROFS 镜像（`ZIP_STORED`），封装 `HarmonyOS Sans SC` 6 字重、`JetBrains Mono Variable` 与 `conf.d/60-asl-host-fonts.conf`（许可证位于 `assets/licenses/app/{harmonyos-sans,jetbrains-mono}-LICENSE.txt`）；宿主侧由 `AppFonts` 经 `ErofsArchive` 直接驱动 Compose `Font(fileDescriptor = ...)` 与 WebView `/__rosetta_fonts/`，客体侧经 `RosettaFontImage` SPI 共享挂载，宿客零重复打包。
- **其余 App 资产**：`assets/ui-image.{tar,json}`（ZIP `STORED`，内置 `rosetta/ui` OCI 控制台镜像）、`assets/grpcjsb/bootstrap.js`（WebView 同源 gRPC 桥接运行时）、`assets/dashboard/shell_bridge.js`（仪表盘壳脚本）与 `assets/licenses/`（第三方开源许可证归档）。

`DevToolsProvider`（`:boss` 进程，归属可选 `split_devtools`）提供三条路由：

- `/host/devtools`：经 `ProcessContext.openAsset` 流式写入新管道供宿主机拉取（未命中时按指纹单槽缓存刷新 `AssetManager` 重试；无缓存 FD 或暂存文件；Windows 拉取后另存为 `devtools.exe`）；
- `/attach/<port>/<token>`：runsc 接入握手，见[启动握手与流协议](../devtools/protocol.md)；
- `/help`：经 `ProcessContext.withFreshResources` 按设备语言返回 `devtools/kotlin/src/main/res/values*/strings.xml` 中的 `devtools_provider_help` 字符串资源（分包模式下由 `pack_feature_split` 以 `--package-id 0x80` 编译打包进 `split_devtools` 独立 `resources.arsc`，热装后未命中自动刷新重试）：

```sh
adb shell -T content read --uri content://com.github.asl.rosetta.devtools/help
```
