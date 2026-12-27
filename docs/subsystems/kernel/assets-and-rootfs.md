# 运行期资产、`/mnt/asl/` 与 rootfs

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [decorfs](../decorfs/overview.md) · [映射文件](../ipc/executor-channel.md#映射文件协议与闲置缓存) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/container/go/mountspec/` · `framework/container/kotlin/` · `runtime/sentry/go/assets/` · `runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/go/pkg/sentry/fsimpl/hostfonts/` · `runtime/sentry/kotlin/` · `framework/foundation/` · `guest/` · `app/fonts/` · `tools/erofs-packer/`

**容器内可见的文件系统由调用方提供的 rootfs、APK/Split 打包的只读运行期 EROFS 镜像，以及按需挂载的系统字体与 CA 根证书组成。运行时不为普通程序内置安装逻辑，所有静态只读镜像均在构建期打包为无压缩 16 KiB 块 EROFS（`ZIP_STORED` 直存 APK/Split），运行期由 `SentryService` 进程内交付偏移 0 共享 FD 并懒挂入 `/mnt/asl/`。**

- **调用方提供的 rootfs**：由 App、容器引擎（OCI 镜像层）或测试工具显式准备；Sentry 不安装软件、不识别示例目录，也不为普通程序提供专用接口。
- **只读运行期 EROFS 镜像（`/mnt/asl/opt/*`）**：逻辑名 `core.erofs`、`features/{graphics,codec,audio,inference}.erofs` 与宿客同源消费的 `fonts.erofs`，经 `erofs_elf_so` 套 16 KiB 只读 ELF64 头后存入 APK/Split `lib/arm64-v8a/libasl.erofs.<dotted>.so`（`android:extractNativeLibs="false"` + 16 KiB `zipalign -P 16 4`，绝不 `dlopen`）。
- **只读系统字体投影（`/mnt/asl/opt/fonts/system`）**：按 `dev.asl.fonts` 或显示能力经 `fsimpl/hostfonts` 挂载 Android 系统与动态更新字体。
- **只读 CA 根证书投影（`/mnt/asl/run/ssl/ca-certificates.crt`）**：按 `dev.asl.ca-certs=true` 经只读 `tmpfs` 同步 Android 系统与用户信任库。

不进入容器 `/mnt/asl/` 的平级 APK/Split 资产（如宿主 CLI、App UI 字体、固件 `.tar.zst` 与控制台镜像）见[宿主工具资产与 UI 字体](#宿主工具资产与-ui-字体)。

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

- **构建期打包**：通用规则 `erofs_image`（`bazel/rules/erofs_image.bzl`）调用 `//tools/erofs-packer`（基于纯 Go `github.com/erofs/go-erofs`），产出确定性、无压缩、**16 KiB 块大小**（`blkszbits = 14`，兼容 4 KiB 与 16 KiB 页设备）的原始 EROFS 镜像；配套 `erofs_elf_so` 调用 `--wrap-elf` 套固定 16 KiB（`0x4000`）只读 AArch64 `ET_DYN` ELF64 头与 `PT_NOTE`（`ASL_EROFS`，`p_align = 4`），透传 `_validation` 输出组并严禁 `assets/**/*.erofs` 残留。
- **零解压直存**：镜像以标准原生库形式打包至 APK/Split 的 `lib/arm64-v8a/libasl.erofs.<dotted>.so`（配合官方 `zipalign -P 16 4` 与 `bundletool` AAB `PAGE_ALIGNMENT_16K`，全渠道原生保证 16 KiB 对齐，绝不 `dlopen`）。POSIX 权限位（目录与显式可执行文件 `0555`、其余普通文件 `0444`）和真实符号链接（`S_IFLNK | 0777`）直接编码在 EROFS inode 中，无需 `.metadata` 约定文件或宿主解包。
- **动态只读骨架**：运行期 `/mnt/asl/{opt,run}` 由 Sentry 内部 `0555` `tmpfs` 骨架创建，待子挂载装配完毕后封口为只读。

```mermaid
flowchart TB
    Core["guest/{glibc,xta64,init}<br/>erofs_layer"] --> CoreImg["//guest:core_erofs + erofs_elf_so<br/>lib/arm64-v8a/libasl.erofs.core.so"]
    Gfx["guest/graphics:payload"] --> GfxImg["//guest/graphics:graphics_erofs + erofs_elf_so<br/>lib/arm64-v8a/libasl.erofs.features.graphics.so"]
    Codec["guest/codec:payload"] --> CodecImg["//guest/codec:codec_erofs + erofs_elf_so<br/>lib/arm64-v8a/libasl.erofs.features.codec.so"]
    Audio["guest/audio:payload"] --> AudioImg["//guest/audio:audio_erofs + erofs_elf_so<br/>lib/arm64-v8a/libasl.erofs.features.audio.so"]
    Inf["guest/inference:payload"] --> InfImg["//guest/inference:inference_erofs + erofs_elf_so<br/>lib/arm64-v8a/libasl.erofs.features.inference.so"]
    Fonts["app/fonts（HarmonyOS Sans + JetBrains Mono + conf.d）"] --> FontsImg["//app/fonts:fonts_erofs + erofs_elf_so<br/>lib/arm64-v8a/libasl.erofs.fonts.so（HostFontImage SPI）"]
    CoreImg & GfxImg & CodecImg & AudioImg & InfImg & FontsImg --> R["Resources.OpenImage(name)<br/>SentryService 进程内 AssetSlices.Pool 交付 (fd, offset, length)"]
    FontsImg -->|"宿主通用 EROFS 读取器"| HostUI["framework/foundation ErofsArchive（erofs-rs）<br/>mapEntryByteBuffer（Compose AndroidFont）+ WebUiService staticfs /__rosetta_fonts/"]
    CoreImg --> Embed["standalone（tests/hosted/hosted-tests）<br/>自行 go:embed core.erofs -> assets.NewMemory"]
    Embed --> R
    R --> EROFS["Sentry gVisor fsimpl/erofs（ifd, ioff, isize）<br/>进程级 erofsMounts 缓存（按镜像独立 UniqueID）"]
    SysFonts["Android NDK ASystemFontIterator<br/>fsimpl/hostfonts（零常驻 FD · 零拷贝 mmap）"] -->|"按 dev.asl.fonts / graphics 懒挂"| OptFonts["/mnt/asl/opt/fonts/{system,host/bundled,fonts.conf}"]
    EROFS -->|"核心三层只读子挂载"| Skel["容器 /mnt/asl/（内部 0555 tmpfs 骨架）<br/>opt/{glibc,init,xta64}"]
    EROFS -->|"按当前容器/子容器能力懒挂"| OptFeat["/mnt/asl/opt/{graphics,codec,audio,inference}"]
    EROFS -->|"HostFontImage SPI 懒挂"| OptFonts
    EROFS -->|"opt/init/tini 只读 bind"| B["容器 /sbin/docker-init"]
    CAStore["Android KeyStore('AndroidCAStore')<br/>AndroidCaCertStore + ACTION_TRUST_STORE_CHANGED"] -->|"按 dev.asl.ca-certs=true 挂只读 tmpfs · 原子热更新"| RunSSL["容器 /mnt/asl/run/ssl/ca-certificates.crt (0444)"]
    Host["宿主 Audio / Graphics / Inference<br/>socket + 可写 tmpfs"] -->|"spec.Mounts 装配后 SetMountReadOnly 封口"| Run["容器 /mnt/asl/run/{pulse,graphics,inference,xdg}"]
```

### 客体载荷与共享字体镜像清单

`//guest:core_erofs` 同时供 APK 与 standalone 探针同源消费。4 张独立特征镜像以内容目录为根（不含 `opt/*` 外壳），按需直接挂至 `/mnt/asl/opt/<target>`；`//app/fonts:fonts_erofs` 经框架中立 `HostFontImage` SPI 注册，供宿主 UI 与客体容器同源消费。

| 逻辑名 / `.so` 路径与构建目标 | 容器挂载点 | 开启条件与内容职责 |
|---|---|---|
| `core.erofs` → `lib/arm64-v8a/libasl.erofs.core.so`（`//guest:core_erofs`） | `/mnt/asl/opt/{init,glibc,xta64}` | 始终预挂：静态 ARM64 `tini`（`--init` 只读 bind 到 `/sbin/docker-init`）、私有 AArch64 glibc/`ld-linux-aarch64.so.1`/`libgcc_s.so.1`，以及 `xta64` 载荷（`boot`、Box64/Box32 配置与 Wine PE DLL `opt/xta64/wine/{asl.xtajit64.dll,asl.xtajit.dll}`） |
| `features/graphics.erofs` → `lib/arm64-v8a/libasl.erofs.features.graphics.so`（`//guest/graphics:graphics_erofs`） | `/mnt/asl/opt/graphics` | `dev.asl.graphics=true` 或 `dev.asl.virtgpu.socket != ""` 时懒挂：`bin/`（`asl-guest-agent`、`asl-desktop-session`）、`lib/`、`lib/private/`（`libasl.graphics.{egl,gbm,vulkan}.so`/gfxstream/MobileGlues）、`lib/zink/`、`lib/xta64/`、`share/` 与 Vulkan ICD JSON，见[客体渲染栈](../graphics/rendering.md) |
| `features/codec.erofs` → `lib/arm64-v8a/libasl.erofs.features.codec.so`（`//guest/codec:codec_erofs`） | `/mnt/asl/opt/codec` | 当且仅当 `isRoot && r.devices.codecActive`（仅根容器）时懒挂：客体 VA-API 硬编解码驱动 `lib/dri/libasl.codec.vaapi.so` 及符号链接 `lib/dri/asl_drv_video.so`，见[硬件视频编解码](../media/codec.md) |
| `features/audio.erofs` → `lib/arm64-v8a/libasl.erofs.features.audio.so`（`//guest/audio:audio_erofs`） | `/mnt/asl/opt/audio` | 容器或子容器声明 `dev.asl.audio=true` 时懒挂：ALSA 与 PipeWire 客户端只读配置模板 |
| `features/inference.erofs` → `lib/arm64-v8a/libasl.erofs.features.inference.so`（`//guest/inference:inference_erofs`） | `/mnt/asl/opt/inference` | `dev.asl.inference=true` 或 `dev.asl.inference.socket != ""` 时懒挂：面向容器内 LLM 代理与开发者的 KServe v2 推理接入指南 `README.md`，见[宿主加速推理子系统](../inference/overview.md) |
| `fonts.erofs` → `lib/arm64-v8a/libasl.erofs.fonts.so`（`//app/fonts:fonts_erofs`） | `/mnt/asl/opt/fonts/host/bundled` | `dev.asl.fonts=true`（或开启显示且未设 `dev.asl.fonts=false`）时按 `HostFontImage` SPI 懒挂：`harmonyos-sans/`（6 字重）、`jetbrains-mono/JetBrainsMono-Variable.ttf` 与 `conf.d/60-asl-host-fonts.conf`；同源供宿主 Compose/WebView/WebUI 经 `ErofsArchive` 与 `AssetSlices.locateErofsSlice` 读取 |

### `Resources` 接口、16 KiB 对齐直映单切片交付与回退（零 AppFuse）

容器挂载路径常量与镜像名（`CoreImageName`、`FeatureImageName`、`Fonts*`、`SSLRunMount`、`CACertsFilePath`、`SourcePath`）统一定义在零依赖、零 `embedsrcs` 的 `framework/container/go/mountspec`，供 `runtime/engine/go` 与 `runtime/sentry/go` 共用。

`runtime/sentry/go/assets`（同样零 `guest/` 依赖与零 `embedsrcs`）实现多 EROFS `Resources`/`ResourceManager` 与内存后端 `MemoryResources`（`NewMemory`），对外暴露 `OpenImage(name string) (ImageSlice, error)`，向 Sentry 交付 `(fd, offset, length)`，由 `boot.mountResourceImage` 经 `ifd=%d,ioff=%d,isize=%d` 移交 gVisor `fsimpl/erofs` `OpenImageRange`（补丁 #16）。

```mermaid
sequenceDiagram
    participant S as Sentry / boot (Go)
    participant H as SentryHostBinderAdapter / AssetSlices.Pool (同进程)
    participant K as Android 内核 / APK Page Cache
    participant E as executor
    S->>H: 启动内核打开 core.erofs，容器按需懒打开 features/*.erofs / fonts.erofs
    opt 该镜像首次打开
        H->>H: AssetSlices.openErofsSlice 查 nativeLibraryDir 或指纹缓存的 APK 索引
        H->>H: ApkErofsLocator 解析 ZIP/ZIP64 CD + LFH + ELF64 PT_NOTE（ASL_EROFS）
        H->>K: 若 16 KiB 页对齐则在 sliceOffset 探测 PROT_READ + MAP_SHARED
        alt 对齐且映射成功
            Note over H: 经 SentryService 持有的 AssetSlices.Pool 缓存至 onClose() 并清理 cache/asset-fd/<scope>/
        else 条目重压缩、未页对齐或拒绝映射
            H->>H: 按 (dev,ino,size,mtim,lfhOffset,compSize,uncompSize,crc32) 原子提取纯 EROFS 载荷至 cacheDir/asset-fd/<scope>/<fp>/
            Note over H: 返回 (stagedPfd, 0, payloadSize)
        end
    end
    H-->>S: dup 后返回 AssetSlice(fd, offset, length, errno=0)
    S->>S: VFS.MountDisconnected(erofs, ifd=fd,ioff=offset,isize=length, UniqueID=name)
    S->>E: 映射容器内 /mnt/asl/* ELF/SO 时叠加 BaseOffset() 并捐出 FD
    E->>K: 直接按 APK/SO 内偏移 mmap（直击内核 Page Cache，零 AppFuse 零落盘）
```

#### `AssetSlices` 与 `ApkErofsLocator` 共享底座

- **统一入口**：`framework/foundation/kotlin` 按每文件单一顶层类型拆分为 `AssetSlice`、`AssetSliceLocation`、`ApkErofsLocator` 与 `AssetSlices`，为 `SentryService`、`WebUiService`、`ErofsArchive` 与 `ZstdBundles` 提供单飞共享 `Pool`、双射逻辑名校验（禁止段内 `.`）、`openErofsSlice` / `locateErofsSlice` 及缓存段校验/清理辅助。
- **解析与直映优先**：纯 JVM `FileChannel` 解析器 `ApkErofsLocator` 依次支持 ZIP EOCD 逆向扫描（校验 comment/CD 边界防伪签名）、ZIP64 `0x0001` 条件字段、GP bit 3 安全 CD 读取（拒绝加密）、真实 LFH `nameLen+extraLen` 与 ELF64 `PT_NOTE`（`ASL_EROFS`，兼容 `p_align = 4/8`）；优先命中 `nativeLibraryDir`（外部强启 `extractNativeLibs="true"`）或按指纹缓存的 APK/Split 索引（仅对 `ProcessContext.application` 读写进程级缓存，并在未命中/`ENOENT` 时重查一次 `liveApplicationInfo`），在 `sliceOffset` 处探测 `MAP_SHARED`。
- **持久化缓存回退**：若条目被重压缩为 `DEFLATED`、偏移未页对齐或 `mmap` 返回 `EACCES`/`EPERM`/`ENODEV`/`EOPNOTSUPP`/`ENOSYS`/`EINVAL`，则复用 `java.util.zip.ZipFile`（或 `FileChannel.transferTo`）原子提取**纯 EROFS 载荷**至 `<cacheDir>/<cacheSubdir>/<scope>/<fp>/<sha256(key)>.asset` 并返回 `offset = 0`；直映快路径同步清理 `<cacheDir>/asset-fd/<scope>/`。
- **进程内生命周期**：`SentryService` 在进程内直接持有 `AssetSlices.Pool`，跨 `onHostAttached` Supervisor 认养保持不变，在 `SentryService.onClose()` 完成 `runtime?.stop()` 与 `children.close()` 后释放；每次 `openAssetSlice` 均返回独立 `dup()`ed FD 供 Go `Close()` 关闭。

#### 宿主读取、懒挂载与子系统覆盖

- **通用宿主 EROFS 读取器（`ErofsArchive`）**：`framework/foundation/rust/jni` 基于纯 Rust `erofs-rs 0.3.0`（零 `unsafe`）在无锁 `pread` FD 切片（`FdSliceImage`）上提供 `NativeErofsArchive` 与 `NativeErofsFile::flat_extent()`（导出 `ErofsFileExtent`，覆盖 `FLAT_PLAIN` 与单块 `FLAT_INLINE`）。Kotlin 侧 `ErofsArchive.openAsset` 改走 `AssetSlices.openErofsSlice`，提供流式 `openEntryStream(path)` 与只读 `mapEntryByteBuffer(path)`（对平面区间使用 `dup()` + `FileChannel.map(READ_ONLY, extent.offset, extent.length)` 零拷贝直映，其余回退 `ByteBuffer.allocateDirect` + `readAt`，恒满足 `isDirect == true`）。
- **进程级 EROFS 缓存与懒挂载**：`boot.New` 以 `ifd=%d,ioff=%d,isize=%d` 和唯一 `checkpoint.ResourceID{ContainerName: "asl", Path: imageName}` 预挂 `core.erofs`；`Runtime` 在 `r.mu` 下缓存进程级 `erofsMounts`，`Close()` 时逐一 `DecRef`。构建挂载命名空间时，在 `/mnt/asl` 挂内部 `0555` `tmpfs` 骨架、建 `opt`/`run` 目录并只读绑定 `core.erofs` 的 `opt/{glibc,init,xta64}`（`--init` 等指向 `<dataDir>/assets/...` 的只读 OCI bind 同样直接派生子挂载）。随后按容器/子容器的 `spec.Annotations` 懒挂特征镜像与共享字体，待 `spec.Mounts` 装配完 `/mnt/asl/run/*` 后调用 `SetMountReadOnly(aslRootMnt, true)` 封口只读（不影响可写子挂载如 `/mnt/asl/run/xdg`）。
- **standalone / 测试模式**：调用方通过 `assets.NewMemory(images)` 将字节切片写入匿名 memfd（同时实现 `Resources` 与 `proxy.AssetFiles`，返回偏移 `0`）。`tests/hosted/hosted-tests` 经 `go:embed` 注入 `core.erofs`，`tests/guest-erofs` 校验真实 `core.erofs` 布局与 QEMU 挂载，`boot_test` 使用内存合成的微型 16 KiB EROFS。
- **子系统覆盖挂载**：引擎在骨架封口前挂载各子系统的运行期目录：
  - 音频（`dev.asl.audio=true`）：挂载 `/mnt/asl/run/pulse`，见[音频子系统](../media/audio.md)。
  - 图形（`dev.asl.graphics=true`）：挂载 `/mnt/asl/run/graphics` 与可写 `tmpfs` `/mnt/asl/run/xdg`，见[图形架构](../graphics/architecture.md)。
  - 推理（`dev.asl.inference=true`）：挂载只读 `/mnt/asl/run/inference` 与可写模型仓 `/mnt/inference/models`，见[宿主加速推理](../inference/overview.md)。
- **Checkpoint 兼容**：各 EROFS 镜像按 `imageName` 作为 `UniqueID` 参与状态保存并写入 `asl.resource-images` 供恢复精准重开（启用共享字体的容器不支持 checkpoint），详见 [checkpoint 与 restore](checkpoint.md)。

---

## 系统与宿主字体只读共享

当容器声明 `dev.asl.fonts=true`（或开启 `dev.asl.graphics=true` / `dev.asl.virtgpu.socket` 且未显式设 `dev.asl.fonts=false`，共享网络子容器可独立开关）时，Sentry 在 `/mnt/asl/opt/fonts` 下只读挂载系统与宿主字体，并注入 `FONTCONFIG_FILE=/mnt/asl/opt/fonts/fonts.conf`（不覆盖调用方已设值）：

- **Android 系统与动态更新字体（`/mnt/asl/opt/fonts/system`）**：
  - 枚举：Android 侧经 NDK `<android/system_fonts.h>`（`ASystemFontIterator`，API 29+，链接 `-landroid`）枚举可读字体，覆盖 `/system/fonts` 与 Android 12+ `/data/fonts/files`，无需扫描不可遍历的 `0771` 目录。按 `(dev, ino)` 去重，优先让 `/data/fonts/files/` 保留无后缀规范基名，同名不同文件附带确定性短 SHA-256 后缀。
  - VFS 实现：薄只读 `runtime/sentry/go/pkg/sentry/fsimpl/hostfonts`（基于 `kernfs`，标注 `+stateify savable`）在进程内单挂载复用且**零常驻宿主 FD**。打开时按需 `open(O_RDONLY)`，映射经 `vfs.GenericConfigureMMap` 与 `fsutil.MmapFileRefs` 零拷贝直通宿主页缓存，FD 与 VMA 全部释放后立即关闭宿主 FD。
- **宿主随包字体（`/mnt/asl/opt/fonts/host/<id>`）**：
  - 框架中立 SPI：`//framework/container/kotlin:driver`（`com.github.asl.container`）定义 `HostFontImage`（`id` + `imageName`）；`SentryService` 经 `HostFontImageRegistry`（`SplitServiceCache`）发现提供者并传给 `Sentry.Boot`，由 Sentry 复用 `ensureErofsMountLocked` 懒挂。
  - Rosetta 注册：`app/base` 通过 `@AutoService(HostFontImage::class)` 注册 `RosettaFontImage(id = "bundled", imageName = "fonts.erofs")`，将 `HarmonyOS Sans SC`（6 字重）、`JetBrains Mono Variable` 与 `conf.d/60-asl-host-fonts.conf` 挂入 `/mnt/asl/opt/fonts/host/bundled`。
- **动态 `fonts.conf`（`/mnt/asl/opt/fonts/fonts.conf`，`0444` 只读）**：Sentry 根据实际挂载目录动态生成 fontconfig 配置，通过 `<include ignore_missing="yes">/etc/fonts/fonts.conf</include>` 保留容器自有字体，并加入各 `/mnt/asl/opt/fonts/host/<id>`（含 `conf.d`）及 `/mnt/asl/opt/fonts/system`。同时配置 `<cachedir prefix="xdg">fontconfig</cachedir>` 与 `<cachedir>/tmp/fontconfig-cache</cachedir>` 以兼容只读根文件系统。

---

## 系统与用户 CA 根证书只读同步

当容器显式声明 `dev.asl.ca-certs=true`（缺省 `false`，独立容器与共享网络子容器均可独立开关）时，Sentry 将宿主机 Android 信任库投影到 `/mnt/asl/run/ssl/ca-certificates.crt`，并注入 `SSL_CERT_FILE=/mnt/asl/run/ssl/ca-certificates.crt`（不覆写调用方已设值）。非法布尔值在 `engine`、`SentryService` 与 `boot` 均立即报错；启用时禁止 OCI `spec.Mounts` 覆盖 `/mnt/asl/run/ssl` 的任一祖先或子路径。

- **零权限证书采集（`AndroidCaCertStore`）**：`framework/foundation/kotlin` 通过公开 SDK `KeyStore.getInstance("AndroidCAStore")` 读取全部可信 X.509 根证书，覆盖 Android 10–13 `/system/etc/security/cacerts`、Android 14+ Conscrypt APEX `/apex/com.android.conscrypt/cacerts` 与用户安装的根证书，并自动排除已停用 CA。证书去重并确定性排序后输出 RFC 7468 纯 LF PEM；坏条目记录警告跳过，有效证书为 0 时报错。
- **只读共享 `tmpfs`**：Sentry 使用未修改上游 gVisor `tmpfs`（`mode=0555`、`DisableDefaultSizeLimit: true`）以只读方式挂载 `/mnt/asl/run/ssl`，含 guest uid 0 在内的写/删/改名操作均返回 `EROFS`。同 Sentry 内启用该能力的主/子容器共享同一 `tmpfs` 实例，零宿主文件与 FD，完整支持 [checkpoint 与 restore](checkpoint.md)。
- **动态监听与去重推送**：`SentryService` 按需开启 `AndroidCaCertStore.Session`，先在 `QueuedWork.handler` 上以 `RECEIVER_NOT_EXPORTED` 注册 `KeyChain.ACTION_TRUST_STORE_CHANGED`，再在 `Dispatchers.IO` 读取首包。信任库变更时经 `Channel(CONFLATED)` 合并事件、比对 SHA-256 去重后调用 `Sentry.UpdateCACerts`。
- **POSIX 原子热更新**：内核按需建立临时可写断开挂载（操作完毕立即 `DecRef`），写入 `0444` 临时文件 `.ca-certificates.crt.tmp` 再 `RenameAt` 替换 `ca-certificates.crt`。已打开的旧 FD 保持旧 inode 快照不撕裂，新 `open()` 立即读到最新证书束。
- **`SSL_CERT_FILE` 生态覆盖**：
  - **直接生效**：OpenSSL 系工具与库（`curl`、`apk`、`wget`、OpenSSL 版 `git`）、Go `crypto/x509`、Rust `openssl` / `rustls-native-certs`、Python `ssl`（及启用 `truststore` 的 `pip`）。
  - **需显式指向 `/mnt/asl/run/ssl/ca-certificates.crt`**：Debian `apt`（设 `Acquire::https::CaInfo`）、使用内置 `certifi` 的 Python `requests` / `pip`（设 `REQUESTS_CA_BUNDLE` / `PIP_CERT`）、GnuTLS 版 `git`（设 `GIT_SSL_CAINFO` / `http.sslCAInfo`）、Node.js（设 `NODE_EXTRA_CA_CERTS`）及 Java/NSS truststore。

---

## 宿主工具资产与 UI 字体

以下 APK/Split 资产服务于宿主机工具、App UI 与宿主侧硬件加速服务，均不进入容器 `/mnt/asl/`（按需解压与缓存目录布局见[应用数据目录与存储布局](../../architecture/storage-layout.md)）：

- **`assets/host/devtools`**：单一双架构（`x86_64` + `aarch64`）Fat APE 可执行文件，由 `//devtools/python/cli:devtools` 基于 `cosmo-python` 打包并以 ZIP `STORED` 存入可选 `split_devtools` 与全量单包（基础 `base.apk` 不含 `host/` 资产）。
- **`lib/arm64-v8a/libasl.erofs.fonts.so`**：无压缩 16 KiB EROFS 镜像套 16 KiB 只读 ELF64 头（`//app/fonts:fonts_erofs` + `erofs_elf_so`），封装 `HarmonyOS Sans SC`（6 字重）、`JetBrains Mono Variable` 与 `conf.d/60-asl-host-fonts.conf`。宿主由 `AppFonts` 经 `ErofsArchive.mapEntryByteBuffer` 驱动 Compose `AndroidFont`，WebView 与外部浏览器 `/__rosetta_fonts/` 由 `WebUiService` 经 `AssetSlices.locateErofsSlice` 交给 Go `staticfs.go` 按需读取，客体经 `HostFontImage` SPI（`RosettaFontImage` 实现）共享挂载，宿客零重复打包。
- **分包固实固件归档（`ZstdBundle` SPI）**：按需硬件加速分包（如 `split_inference_qnn` 的 `assets/inference/qnn/skel.tar.zst`）以固实 `.tar.zst`（ZIP `STORED`）存放 NPU/DSP 固件，首次激活时由 `ZstdBundles` 原子解压至 `<noBackupFilesDir>/zstd-bundles/<id>/<ver>/`，卸载后由 `:supervisor` 自动回收孤儿目录。
- **其余 App 资产**：`assets/webui/*`（`ZIP_DEFLATED` 压缩资产目录，来自 `//app/webui/ts:dist`，含合入的 `shell.ts`；由 WebView 本地拦截与 Go `staticfs.go` 懒读 `base.apk` 同源服务）、`assets/grpcjsb/bootstrap.js`（WebView 同源 gRPC 桥接）与 `assets/licenses/`（含 `assets/licenses/app/webui-upstream-BSD-3-Clause.txt`，源自 `app/webui/LICENSE.upstream` 等第三方开源许可证归档）。

`DevToolsProvider`（`:supervisor` 进程，归属可选 `split_devtools`）对外提供 `/host/devtools`（流式拉取宿主 CLI；Windows 另存为 `devtools.exe`）、`/attach/<port>/<token>`（runsc 接入握手）与 `/help`（按设备语言返回本地化帮助）三条路由，鉴权与流协议见[启动握手与流协议](../devtools/protocol.md)：

```sh
adb shell -T content read --uri content://com.github.asl.rosetta.devtools/help
```
