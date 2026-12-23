# 运行期资产、`/mnt/asl/` 与 rootfs

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [decorfs](../decorfs/overview.md) · [映射文件](../ipc/executor-channel.md#映射文件协议与闲置缓存) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/core/go/mountspec/` · `runtime/core/go/sentry/assets/` · `runtime/core/kotlin/` · `framework/foundation/` · `bindings/zstd/` · `guest/` · `tools/erofs-packer/` · `tools/zstd-seekable/`

**容器内看见的文件系统由调用方提供的 rootfs 与随 APK 打包的只读运行期资产镜像（`assets/core.erofs.zst` + `assets/features/{display,codec,audio,inference}.erofs.zst` → 解压映射为 `/mnt/asl/`）两部分组成：core 不为普通程序内置安装逻辑，全部运行期静态载荷由 Bazel 在构建期按职责打包为 5 张确定性无压缩 16 KiB 块 EROFS 镜像，再离线压缩为 Zstd Seekable Format（`ZIP_STORED` 存入 APK/Split），运行期由 `AssetFileProvider` 经 AppFuse 按需随机解压交付偏移 0 共享 FD，并由未修改上游 gVisor `fsimpl/erofs` 按容器能力懒挂入 `/mnt/asl/` `0555` 只读骨架。**

1. **调用方提供的 rootfs**：由 App、容器引擎（OCI 镜像层）或测试工具显式准备；core 不安装软件、不识别示例目录，也不为普通程序提供专用接口。
2. **随 APK 打包的只读运行期资产镜像（`assets/core.erofs.zst` 与 `assets/features/{display,codec,audio,inference}.erofs.zst` → `/mnt/asl/`）**：核心镜像提供客体初始化程序、私有 glibc 与 `xta64` 兼容层；四张独立特征镜像分别承载图形与桌面载荷、VA-API 硬编解码驱动、音频客户端配置模板及推理服务客体上下文指南。另有平级的 APK 资产（`assets/host/devtools`、`assets/fonts/harmonyos-sans/`、`assets/ui-image.{tar,json}`、`assets/grpcjsb/bootstrap.js`、`assets/dashboard/shell_bridge.js` 与 `assets/licenses/`）供宿主机工具与 App UI 使用，不进入容器 `/mnt/asl/`。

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

构建期由通用规则 `erofs_image`（`bazel/rules/erofs_image.bzl`）调用 `//tools/erofs-packer`（基于官方纯 Go 库 `github.com/erofs/go-erofs`），将客体静态载荷按核心与特征拆分为 **5 张**确定性、无压缩、**16 KiB 块大小**（`blkszbits = 14`，兼容 4 KiB 与 16 KiB 页 Android 设备）的 EROFS 镜像；供 APK/Split 分发时，再由通用规则 `zstd_seekable`（`bazel/rules/zstd_seekable.bzl`）调用 `//tools/zstd-seekable` 离线按 128 KiB 独立帧、压缩等级 19 封装为标准 **Zstd Seekable Format**（尾部附 `0x184D2A5E` skippable seek table，兼容标准 `zstd -d`）并以 ZIP `STORED` 存入 APK `assets/*.erofs.zst`：POSIX 权限位（目录 `0555`、显式可执行文件 `0555`、其余普通文件 `0444`）与真实符号链接（`S_IFLNK | 0777`）原生编码在 EROFS inode 中，无需 `.metadata` 约定文件或宿主全量解包；运行期挂载点 `/mnt/asl/{opt,run}` 由 Sentry 内部 `0555` `tmpfs` 骨架动态创建并在装配完成后封口为只读。

```mermaid
flowchart TB
    Core["guest/{glibc,xta64,init}<br/>erofs_layer"] --> CoreImg["//guest:core_erofs -> //app:core_erofs_zst<br/>assets/core.erofs.zst（16 KiB EROFS · 128 KiB Seekable Zstd）"]
    Disp["guest/graphics:payload"] --> DispImg["//guest/graphics:display_erofs -> //app:display_erofs_zst<br/>assets/features/display.erofs.zst"]
    Codec["guest/codec:payload"] --> CodecImg["//guest/codec:codec_erofs -> //app:codec_erofs_zst<br/>assets/features/codec.erofs.zst"]
    Audio["guest/audio:payload"] --> AudioImg["//guest/audio:audio_erofs -> //app:audio_erofs_zst<br/>assets/features/audio.erofs.zst"]
    Inf["guest/inference:payload"] --> InfImg["//guest/inference:inference_erofs -> //app:inference_erofs_zst<br/>assets/features/inference.erofs.zst"]
    CoreImg & DispImg & CodecImg & AudioImg & InfImg --> R["Resources.OpenImageFD(name)<br/>AssetFileProvider 透明解压并按名交付偏移 0 单一 FD"]
    CoreImg --> Embed["standalone（tests/hosted/hosted-tests）<br/>自行 go:embed 原始 core.erofs -> assets.NewMemory"]
    Embed --> R
    R --> EROFS["Sentry 未修改上游 fsimpl/erofs<br/>进程级 erofsMounts 缓存（按镜像独立 UniqueID）"]
    EROFS -->|"核心三层只读子挂载"| Skel["容器 /mnt/asl/（内部 0555 tmpfs 骨架）<br/>opt/{glibc,init,xta64}"]
    EROFS -->|"按当前容器/子容器能力懒挂"| OptFeat["/mnt/asl/opt/{graphics,codec,audio,inference}"]
    EROFS -->|"opt/init/tini 只读 bind"| B["容器 /sbin/docker-init"]
    Host["宿主 Audio / Display / Inference<br/>socket + 可写 tmpfs"] -->|"spec.Mounts 装配后 SetMountReadOnly 封口"| Run["容器 /mnt/asl/run/{pulse,display,inference,xdg}"]
```

### 客体载荷镜像清单

原始核心镜像 `//guest:core_erofs` 同时供 APK（经 `//app:core_erofs_zst` 压成 seekable `.zst`）与 standalone 探针唯一同源消费；4 张独立特征镜像以内容目录为根（无 `opt/*` 外壳），按需直接挂至 `/mnt/asl/opt/<target>`；Go `mountspec` 与 `Resources` 仍使用逻辑名（`core.erofs`、`features/*.erofs`），由 `AssetFileProvider` 统一打开对应 APK `assets/<name>.zst`：

| 资产路径与构建目标 | 容器挂载点 | 来源模块与内容职责 |
|---|---|---|
| `assets/core.erofs.zst`（`//guest:core_erofs` → `//app:core_erofs_zst`） | `/mnt/asl/opt/{init,glibc,xta64}` | 始终预挂：`//guest/init:payload`（经 SHA-256 校验的静态 ARM64 `krallin/tini`，`--init` 只读 bind 到 `/sbin/docker-init`）、`//guest/glibc:payload`（私有 AArch64 glibc/`ld-linux-aarch64.so.1`/`libgcc_s.so.1`）与 `//guest/xta64:payload`（`boot` 与 Box64 配置） |
| `assets/features/display.erofs.zst`（`//guest/graphics:display_erofs` → `//app:display_erofs_zst`） | `/mnt/asl/opt/graphics` | 启用 `dev.asl.display=true` 或 `dev.asl.virtgpu.socket` 时懒挂：`bin/`（`asl-guest-agent`、`asl-desktop-session`）、`lib/`、`lib/private/`（`libasl.graphics.{egl,gbm,vulkan}.so`/gfxstream/MobileGlues）、`lib/zink/`（Mesa Zink）、`lib/xta64/`、`share/` 与 Vulkan ICD JSON，见[客体渲染栈](../display/rendering.md) |
| `assets/features/codec.erofs.zst`（`//guest/codec:codec_erofs` → `//app:codec_erofs_zst`） | `/mnt/asl/opt/codec` | 当且仅当 `r.codecActive == true` 时懒挂：独立客体 VA-API 硬件编解码驱动 `lib/dri/libasl.codec.vaapi.so` 及 `libva` 符号链接 `lib/dri/asl_drv_video.so`（支持 `/dev/video32` 硬解与 `/dev/video33` 硬编），见[硬件视频编解码](../media/codec.md) |
| `assets/features/audio.erofs.zst`（`//guest/audio:audio_erofs` → `//app:audio_erofs_zst`） | `/mnt/asl/opt/audio` | 容器或子容器声明 `dev.asl.audio=true` 时懒挂：ALSA 与 PipeWire 客户端只读配置模板 |
| `assets/features/inference.erofs.zst`（`//guest/inference:inference_erofs` → `//app:inference_erofs_zst`） | `/mnt/asl/opt/inference` | 容器声明 `dev.asl.inference=true` 时懒挂：面向容器内 LLM 代理与开发者的 KServe v2 推理接入上下文指南（`AGENTS.md` 及符号链接 `CLAUDE.md`、`README.md`），见[宿主加速推理子系统](../inference/overview.md) |

### `Resources` 接口、Seekable Zstd + AppFuse 单 FD 交付与回退

容器 `/mnt/asl` 挂载路径常量、`CoreImageName`、`FeatureImageName(name)` 与 `SourcePath` 独立定义于零依赖、零 `embedsrcs` 的 `runtime/core/go/mountspec`（供 `runtime/engine/go` 与 `runtime/core/go/sentry` 共用）；`runtime/core/go/sentry/assets`（同样零 `guest/` 依赖、零 `embedsrcs`）负责多 EROFS `Resources`/`ResourceManager`（无条件委托 `proxy.AssetFiles`）与内存后端 `MemoryResources`（`NewMemory`），对外暴露 `OpenImageFD(name string) (int, error)`，按逻辑镜像名向 Sentry 交付偏移从 0 开始、可读且可共享映射的未压缩 EROFS 文件描述符（调用方接管所有权，随后由 `boot.mountResourceImage` 移交未修改上游 `fsimpl/erofs`）：

```mermaid
sequenceDiagram
    participant S as Sentry / boot
    participant U as AssetFileProvider（:boss）
    participant K as Android 内核
    participant E as executor
    S->>U: 启动内核打开 core.erofs，容器按需懒打开 features/*.erofs
    opt 该镜像首次打开
        U->>U: openFd("<name>.zst") -> SeekableZstdReader（dup FD + 校验尾部 seek table）
        U->>K: 注册只读 AppFuse 代理（QueuedWork.handler，4 帧 LRU 按需解压；ENOENT 且 splitSourceDirs 变化时刷新 assetContext 重试一次）
        K-->>U: 原始 proxy FD（偏移 0）
        U->>K: PROT_READ + MAP_SHARED 试映射一页并解除
        alt 映射成功
            Note over U: 按名缓存代理 FD 至进程退出并回收 cache/asset-fd/
        else AppFuse 不可用或拒绝映射
            U->>U: 以 seek table 的 uncompressedSize 校验 cacheDir/asset-fd/<apkTag>/<sha256(name)>.asset，不一致则 AtomicFile + decompressTo 原子解压并清旧
            Note over U: 复用持久化解压缓存文件只读 FD
        end
    end
    U-->>S: ContentProvider 返回 dup，接收端 detachFd
    S->>S: VFS.MountDisconnected(erofs, ifd=fd, UniqueID=name)
    S->>E: 映射容器内 /mnt/asl/* ELF/SO 时捐出对应 EROFS 镜像 FD
    E->>K: 直接按镜像内偏移 mmap（命中内核 FUSE page cache 后零解压）
```

- **Seekable Zstd + AppFuse 优先、单次判定与 Split 热刷新**：`AssetFileProvider`（归属 `runtime/core/kotlin`，声明 `android:process=":boss"` 以复用唯一 FGS 生命周期避免 Android 14+ Cached App Freezer 冻结 AppFuse 读取循环，与 `framework/process` 完全解耦）统一按 `"<name>.zst"` 打开 APK 内 `ZIP_STORED` 的 Zstd Seekable 资产，并维护 `@Volatile assetContext`（遇 `FileNotFoundException` 且检测到 `splitSourceDirs` 指纹变化时以 `createPackageContext` 刷新后重试一次）。原生解码层复用 `//bindings/zstd`（`libzstd.so`）与 `//framework/foundation/rust/jni`（UniFFI 0.33 `NativeSeekableZstd` + `SeekableZstdReader`，通过 `fcntl_dupfd_cloexec` 接管底层 FD 切片、4 帧固定槽位 LRU 帧缓存与 `&mut [u8]` 直写 direct `ByteBuffer` 消除热路径拷贝与堆分配），回调复用进程共享 `QueuedWork.handler`；首次打开某镜像时注册 AppFuse 只读代理并试映射一页确认可用，热页由内核 FUSE page cache 跨全部 Sentry/executor 共享且零重复解压。若 `StorageManager` 不可用或映射返回 `EACCES`/`EPERM`/`ENODEV`/`EOPNOTSUPP`/`ENOSYS`，则以 seek table 解析出的精确解压长度与安装 APK（含 split APK）`stat` 指纹校验 `<cacheDir>/asset-fd/<apkTag>/<sha256(name)>.asset` 持久化缓存，不一致或缺失时经 `androidx.core.util.AtomicFile` + `SeekableZstdReader.decompressTo` 顺序解压落盘并清理旧目录（重启命中时仅读尾部 seek table，零解压）。每张镜像成功打开的原件 FD 缓存至 `:boss` 进程退出，跨全部 Sentry/executor 共享唯一内核 inode 与页缓存。
- **零补丁上游 EROFS 懒挂载与骨架封口**：`boot.New` 以 `ifd=<fd>` 与唯一 `checkpoint.ResourceID{ContainerName: "asl", Path: imageName}` 预挂 `core.erofs`；`Runtime` 持有 `resources` 与受 `r.mu` 保护的进程级缓存 `erofsMounts map[string]*vfs.Mount`（`Close()` 逐一 `DecRef`）。构建容器/子容器挂载命名空间时，在 `/mnt/asl` 挂内部 `tmpfs`（`mode=0555`），以 `0o555` 建 `/mnt/asl/opt`、`/mnt/asl/run` 与挂载点，只读绑定 `core.erofs` 内 `opt/{glibc,init,xta64}`（OCI `ro` `bind` 落在 `<dataDir>/assets/...` 如 `--init` 同样直接派生只读子挂载），并按当前容器/子容器自身 `spec.Annotations` 懒挂特征镜像；待 `spec.Mounts` 装配 `/mnt/asl/run/*` 后调用 `SetMountReadOnly(aslRootMnt, true)` 封口只读（子挂载如可写 `/mnt/asl/run/xdg` 不受影响）。
- **standalone / 测试模式**：调用方自行提供字节切片并经 `assets.NewMemory(images)` 写入匿名 memfd（同时实现 `Resources` 与 `proxy.AssetFiles`）：`tests/hosted/hosted-tests` 自行 `go:embed` `//guest:core_erofs` 注入 `sentry.BootWithTransport`，`tests/guest-erofs` 负责真实 `core.erofs` 宿主布局与 QEMU 挂载校验，`boot_test` 使用内存合成的微型 16 KiB EROFS。
- **子系统覆盖挂载**：容器启用音频（`dev.asl.audio=true`）或显示（`dev.asl.display=true`）时，引擎在 `/mnt/asl/run/{pulse,display,xdg}` 上挂载宿主 socket 与可写 `tmpfs`（在骨架封口前完成挂载点创建与连接）。具体协议与客户端配置见[音频子系统](../media/audio.md)与[显示架构](../display/architecture.md)。
- **多 EROFS checkpoint 兼容**：每张挂载的 EROFS 以各自 `imageName` 作为 `InternalFilesystemOptions.UniqueID` 参与状态保存；`Checkpoint()` 在 statefile 头写入排序后的 `asl.resource-images` 清单，`boot.Restore` 精确按该清单调用 `resources.OpenImageFD(name)` 填入 `vfs.CtxRestoreFilesystemFDMap`（防缺失 panic、防多开泄漏），并保留 `r.resources` 与从 `/mnt/asl/opt/*` 恢复 `r.coreSubmounts`/`r.erofsMounts`，确保恢复后的 `--init` `bindResource`、子容器创建与再次 checkpoint 正常工作。

---

## 宿主工具资产与 UI 字体

- **`assets/host/devtools`**：与 `core.erofs.zst` 平级的宿主工具，包含单一双架构（`x86_64` + `aarch64`）跨平台 Fat APE 可执行文件（由 `//devtools/python/cli:devtools` 基于 `cosmo-python` 重打包，ZIP `STORED` 不二次压缩打入可选 `split_devtools` 与全量单包，基础 `base.apk` 禁含 `host/` 资产，不进入 EROFS 镜像、`go:embed` 或容器 `/mnt/asl/`）。
- **`assets/fonts/harmonyos-sans/`**：仅包含 Android Compose UI 与 Arcane WebUI 实际使用的 6 个 HarmonyOS Sans / HarmonyOS Sans SC 字重 `.ttf` 文件（SC Regular/Medium/Bold 与 3 个 Italic，APK 内 DEFLATE 压缩；许可证位于 `assets/licenses/app/harmonyos-sans-LICENSE.txt`），不进入 EROFS 镜像或容器。
- **其余 App 资产**：`assets/ui-image.{tar,json}`（ZIP `STORED`，内置 `rosetta/ui` OCI 控制台镜像）、`assets/grpcjsb/bootstrap.js`（WebView 同源 gRPC 桥接运行时）、`assets/dashboard/shell_bridge.js`（仪表盘壳脚本）与 `assets/licenses/`（第三方开源许可证归档）。

`DevToolsProvider`（`:boss` 进程，归属可选 `split_devtools`）提供三条路由：

- `/host/devtools`：经 `AssetManager.open` 流式写入新管道供宿主机拉取（未命中时经 `ApkServiceLoader.freshPackageContext` 刷新 `AssetManager` 重试；无缓存 FD 或暂存文件；Windows 拉取后另存为 `devtools.exe`）；
- `/attach/<port>/<token>`：runsc 接入握手，见[启动握手与流协议](../devtools/protocol.md)；
- `/help`：按设备语言返回 `devtools/kotlin/src/main/res/values*/strings.xml` 中的 `devtools_provider_help` 字符串资源（分包模式下由 `pack_feature_split` 以 `--package-id 0x80` 编译打包进 `split_devtools` 独立 `resources.arsc`）：

```sh
adb shell -T content read --uri content://com.github.asl.rosetta.devtools/help
```
