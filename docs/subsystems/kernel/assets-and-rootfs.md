# 运行期资产、`/mnt/asl/` 与 rootfs

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [存储布局](../../architecture/storage-layout.md) · [decorfs](../decorfs/overview.md) · [映射文件](../ipc/executor-channel.md#映射文件协议与闲置缓存) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/container/go/mountspec/` · `framework/container/kotlin/` · `runtime/sentry/go/assets/` · `runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/go/pkg/sentry/fsimpl/hostfonts/` · `runtime/sentry/kotlin/` · `framework/foundation/` · `guest/` · `app/fonts/` · `tools/erofs-packer/`

**容器内的文件系统由四部分拼装而成：调用方传入的 rootfs、构建期打好的只读运行期镜像（无压缩 16 KiB 块 EROFS，挂在 `/mnt/asl/opt/*`），以及按需挂载的 Android 系统/宿主字体和 CA 根证书。** 运行时本身不内置普通软件的安装逻辑。所有只读 EROFS 镜像都会在开头套一个固定的 16 KiB 只读 ELF64 头，伪装成 `.so` 存放在 APK 或 Split 分包的 `lib/arm64-v8a/libasl.erofs.{name}.so` 中（仅作存放载体，绝不调用 `dlopen`）。容器启动后，`SentryService` 在进程内直接把共享切片的文件描述符（FD）交给内核，按需懒挂载进 `/mnt/asl/`，全程既不需要 AppFuse，也不用提前解包到磁盘。

```mermaid
flowchart TB
    Root["调用方 rootfs（OCI 目录或镜像层）"] --> DecorFS["Sentry decorfs + gVisor overlay"]
    Images["APK/Split 只读 EROFS 载体：libasl.erofs.{core,features.*,fonts}.so"] --> Pool["SentryService · AssetSlices.Pool（16 KiB 直接映射切片或按指纹解压回退）"]
    Pool --> EROFS["gVisor fsimpl/erofs（进程级 erofsMounts 缓存）"]
    SysFonts["Android ASystemFontIterator · fsimpl/hostfonts（不常驻 FD）"] --> Skel["容器 /mnt/asl/（0555 tmpfs 只读骨架）"]
    CA["AndroidCAStore · 原子热更新只读 tmpfs"] --> Skel
    EROFS -->|"预挂 core + 按标签懒挂 features/fonts"| Skel
    HostRun["宿主音频 · 图形 · 推理套接字与 tmpfs"] --> Skel
    DecorFS & Skel --> VFS["容器 VFS · 标准 execve 与 ELF 装载"]
```

---

## rootfs 是执行输入

| 层次 | 职责边界 |
|---|---|
| App / 容器引擎 / 测试工具 | 负责显式准备 rootfs 目录或 OCI 镜像层（例如测试工具使用构建期拉取的 `@guest_busybox`，正式 APK 不自带 BusyBox） |
| Sentry / `decorfs` | 只按标准 OCI 的 root 和 bind 规则挂载，不会按路径安装、补齐或覆盖普通程序 |
| Sentry / VFS | 按标准 Linux 语义执行文件操作、权限检查与 ELF 装载，不区分也不关心程序来源 |

### 分层 rootfs

容器引擎通过 `SentryArguments.rootfs` 传递镜像层列表（只要列表非空，就会忽略 OCI `root.path`）。因为 Android 宿主不允许普通 App 调用 `mount(2)`，overlay 联合文件系统是在 Sentry 内核里由 gVisor overlay 拼装的，每一层底层都是 `decorfs` 挂载：

| 挂载类型 | 组装语义 |
|---|---|
| `overlay`（`lowerdir=上:…:下`，可选 `upperdir=`、`workdir=`） | `upperdir` 作为可写层，`lowerdir` 从上到下依次作为只读层；如果不传 `upperdir`，整个根目录就是只读的。`workdir`、`index`、`userxattr` 选项在这里不起作用，传入未知选项直接报错 |
| `bind`（`ro` / `rw` / `rbind`） | 直接把单个目录挂为根目录 |

- **目录项（dentry）缓存与 OCI 删除标记（whiteout）**：overlay 会保留 4096 个无引用 dentry，配合下层 `decorfs` 的 `Exclusive` 缓存提升性能（详见 [decorfs 内部架构](../decorfs/internals.md#原生-vfs-实现与-exclusive-缓存)，Sentry 的 `RLIMIT_NOFILE = 32768`）。因为普通 App UID 无法在宿主创建 `0:0` 字符设备，容器里删文件时改为写入 `.wh.{name}` 普通文件，由 `OCIWhiteouts` 解释（见[子模块补丁](../../development/forks.md)）；不透明目录则用 `trusted.overlay.opaque` 扩展属性（xattr）记录。
- **init 启动语义**：与上游 `runsc` 保持一致——init 进程的工作目录不存在时先按 `0755` 权限创建，再按 `root.readonly` 设为只读；`process.args[0]` 不含 `/` 时按 `PATH` 查找。

---

## 多 EROFS 镜像与 `/mnt/asl/` `0555` 动态只读骨架

- **构建期打包**：`erofs_image`（`//tools/erofs-packer`）会打包出确定性、无压缩、块大小为 **16 KiB**（`blkszbits = 14`，同时兼容 4 KiB 与 16 KiB 页设备）的原始 EROFS 镜像，直接编码 POSIX 权限（目录和可执行文件为 `0555`，其余文件为 `0444`）与真实符号链接。配套的 `erofs_elf_so` 会在镜像前加上固定的 16 KiB 只读 AArch64 `ET_DYN` ELF64 头与 `PT_NOTE`（标记 `ASL_EROFS`），再经 `zipalign -P 16 4` 和 AAB 的 `PAGE_ALIGNMENT_16K` 对齐存入 `lib/arm64-v8a/libasl.erofs.{dotted}.so`（严禁残留 `assets/**/*.erofs`）。
- **动态只读骨架**：装配挂载命名空间时，Sentry 先在 `/mnt/asl` 建一个内部 `0555` `tmpfs` 只读骨架，把 `core.erofs` 中的 `opt/{glibc,init,xta64}` 只读绑定进去（开启 `--init` 时还会把 `init` 只读 bind 到 `/sbin/docker-init`），再按 `spec.Annotations` 懒挂载特性镜像和共享字体。等 `spec.Mounts` 把 `/mnt/asl/run/{pulse,graphics,inference,xdg}` 全部挂完后，调用 `SetMountReadOnly` 锁定骨架目录——这一步只锁骨架本身，不影响 `/mnt/asl/run/xdg` 这类可写子挂载。

### 客体载荷与共享字体镜像清单

| 逻辑名 / `.so` 载体 | 容器挂载点 | 开启条件与内容职责 |
|---|---|---|
| `core.erofs` / `libasl.erofs.core.so` | `/mnt/asl/opt/{init,glibc,xta64}` | 始终预挂载：包含静态 ARM64 版 `tini`、私有 AArch64 glibc / `ld-linux` / `libgcc_s`、`xta64` 运行载荷（含来自 `@box64_src` 的 `x64lib/*`（保留 3 条 `libmbed*.so.*` 符号链接）与 `x86lib/*` 兜底运行库及 `licenses/box64`，不携带 Box64 之外的第三方运行库），以及 Wine PE DLL（`asl.xtajit64.dll`、`asl.xtajit.dll`） |
| `features/graphics.erofs` / `libasl.erofs.features.graphics.so` | `/mnt/asl/opt/graphics` | 开启 `dev.asl.graphics=true` 或配置了 `virtgpu.socket` 时懒挂载：包含 `asl-guest-agent`、`asl-desktop-session`、客体图形驱动与 Vulkan ICD JSON（见[客体渲染栈](../graphics/rendering.md)） |
| `features/codec.erofs` / `libasl.erofs.features.codec.so` | `/mnt/asl/opt/codec` | 仅在根容器且硬编解码激活时懒挂载：包含客体 VA-API 驱动 `lib/dri/libasl.codec.vaapi.so` 及 `asl_drv_video.so` 符号链接（见[硬件编解码](../media/codec.md)） |
| `features/audio.erofs` / `libasl.erofs.features.audio.so` | `/mnt/asl/opt/audio` | 开启 `dev.asl.audio=true` 时懒挂载：包含 ALSA、PipeWire 与 WirePlumber 客户端只读配置模板 |
| `features/inference.erofs` / `libasl.erofs.features.inference.so` | `/mnt/asl/opt/inference` | 开启 `dev.asl.inference=true` 或配置了 `inference.socket` 时懒挂载：包含 KServe v2 推理接入上下文指南（见[加速推理](../inference/overview.md)） |
| `fonts.erofs` / `libasl.erofs.fonts.so` | `/mnt/asl/opt/fonts/host/bundled` | 开启 `dev.asl.fonts=true`（或开启了显示且未显式禁用字体）时，通过 `HostFontImage` SPI 懒挂载：包含 `HarmonyOS Sans SC`（6 个字重）、`JetBrains Mono Variable` 与 `60-asl-host-fonts.conf`，同一份镜像也直接供宿主 UI 读取 |

### `AssetSlices` 直映单切片交付与回退（零 AppFuse）

```mermaid
sequenceDiagram
    participant S as Sentry boot · Go
    participant H as SentryService · AssetSlices.Pool
    participant K as Android 内核页缓存
    participant E as executor
    S->>H: 启动预开 core.erofs，容器按需懒开 features/*.erofs · fonts.erofs
    opt 该镜像首次打开
        H->>H: AssetSlices 查 nativeLibraryDir 或 APK 索引，解析 ZIP/ZIP64 + PT_NOTE
        H->>K: 在 16 KiB 对齐偏移处探测 PROT_READ + MAP_SHARED
        alt 直接映射成功
            Note over H: 缓存切片直至 SentryService.onClose() 并清理 cache/asset-fd/
        else 未对齐或拒绝映射
            H->>H: 按文件指纹原子提取纯 EROFS 载荷到 cache/asset-fd/ 并返回偏移 0
        end
    end
    H-->>S: dup 返回 AssetSlice(fd, offset, length)
    S->>S: VFS.MountDisconnected(erofs, ifd, ioff, isize, UniqueID=name)
    S->>E: 映射 /mnt/asl/* 时叠加 BaseOffset() 并交付 FD
    E->>K: 直接按 APK/SO 偏移 mmap（零 AppFuse、零落盘）
```

- **单源路径常量与零依赖接口**：容器挂载路径常量统一定义在 `framework/container/go/mountspec`。`runtime/sentry/go/assets` 提供 `OpenImage(name) -> (fd, offset, length)`，交给 gVisor `fsimpl/erofs` 通过 `OpenImageRange` 挂载，并在 `Runtime.erofsMounts` 中按进程缓存复用。`standalone` 和测试模式则通过 `assets.NewMemory` 写入匿名 memfd（偏移固定为 0）。
- **直接映射解析与回退**：`framework/foundation/kotlin/io` 中的 `ApkErofsLocator` 和 `AssetSlices` 委托 `libasl.foundation.jni.so`（基于 Rust `zip` 和 `goblin` 库实现，全程零 `unsafe`）定位镜像——先查 `nativeLibraryDir`，找不到再查按文件指纹缓存的 APK/Split `ZIP_STORED` 索引（支持 ZIP64 与 `ASL_EROFS` `PT_NOTE`）。如果缓存未命中，会重查 `liveApplicationInfo`；若条目不是无压缩的 `ZIP_STORED`，直接抛出 `IOException`。定位后在切片偏移处试探 `MAP_SHARED` 映射：只有当偏移未按页对齐或 `mmap` 受限时，才会自动回退，按文件指纹把纯 EROFS 载荷原子提取到 `cache/asset-fd/`（目录布局见[存储布局](../../architecture/storage-layout.md)）。
- **宿主同源复用（`ErofsArchive`）**：`libasl.foundation.jni.so` 基于纯 Rust 库 `erofs-rs 0.3.0` 提供无锁 `pread` 与平面区间零拷贝 `FileChannel.map`，支撑宿主 Compose `AppFonts` 和 `:webui` `/__rosetta_fonts/` 直接读取同一份 `fonts.erofs`。
- **兼容 Checkpoint**：各 EROFS 镜像按 `imageName`（`UniqueID`）保存，在 restore 时重新打开并注入最新切片偏移，详见 [checkpoint 与 restore](checkpoint.md)。

---

## 系统与宿主字体只读共享

当容器声明了 `dev.asl.fonts=true`（或者开启了图形显示且没有显式设 `dev.asl.fonts=false`，共享网络子容器可独立开关）时，Sentry 会挂载 `/mnt/asl/opt/fonts`，并注入 `FONTCONFIG_FILE=/mnt/asl/opt/fonts/fonts.conf`（已有值时不覆盖）：

| 挂载点 | 数据源与实现边界 |
|---|---|
| `/mnt/asl/opt/fonts/system` | Android 侧通过 NDK `ASystemFontIterator`（API 29+）枚举 `/system/fonts` 和 `/data/fonts/files`，按 `(dev, ino)` 去重并优先保留动态更新字体及其规范基名。Sentry 通过轻量只读文件系统 `fsimpl/hostfonts` 在进程内复用清单，**不常驻宿主 FD**——真正打开字体文件时才按需 `open(O_RDONLY)` 并零拷贝直接映射宿主页缓存 |
| `/mnt/asl/opt/fonts/host/{id}` | 通过中立的 `HostFontImage` SPI（`HostFontImageRegistry`）发现提供者，由 Sentry 复用 `ensureErofsMountLocked` 懒挂载；Rosetta 在 `app/base` 中把 `fonts.erofs` 注册到了 `bundled` |
| `/mnt/asl/opt/fonts/fonts.conf` | Sentry 动态生成的 `0444` 只读配置：先用 `<include ignore_missing="yes">/etc/fonts/fonts.conf</include>` 保留容器自有字体，再引入宿主与系统字体目录，并配置可写的 `<cachedir>` 兼容只读根目录 |

---

## 系统与用户 CA 根证书只读同步

当容器显式声明 `dev.asl.ca-certs=true`（默认 `false`，主容器和子容器都能独立开关）时，Sentry 会把宿主 Android 信任库投影到 `/mnt/asl/run/ssl/ca-certificates.crt`，并注入 `SSL_CERT_FILE`（已有值时不覆盖）。启用后，禁止通过 OCI `spec.Mounts` 覆盖 `/mnt/asl/run/ssl` 及其任何祖先路径或子路径。

- **采集与热更新**：`AndroidCaCertStore` 通过 Android 公开接口 `KeyStore.getInstance("AndroidCAStore")` 读取系统自带、Conscrypt APEX 与用户安装的根证书（剔除已停用的 CA，去重排序后输出为 RFC 7468 PEM；如果有效证书数为 0 则报错）。`SentryService` 监听系统广播 `ACTION_TRUST_STORE_CHANGED`，合并去重后调用 `Sentry.UpdateCACerts`。内核通过临时可写挂载写入 `.ca-certificates.crt.tmp`，再调用 `RenameAt` 原子替换只读 `tmpfs` 文件——已经打开的旧 FD 继续读到旧快照，不会内容撕裂，且完整支持 [checkpoint 与 restore](checkpoint.md)。
- **工具链兼容边界**：OpenSSL 系工具（`curl`、`apk`、`wget`、基于 OpenSSL 的 `git`）、Go `crypto/x509`、Rust `openssl` / `rustls-native-certs` 以及 Python `ssl` 会直接读取 `SSL_CERT_FILE`。而以下工具需要显式配置指向该路径：Debian `apt`（`Acquire::https::CaInfo`）、自带 `certifi` 的 `requests` / `pip`（`REQUESTS_CA_BUNDLE` / `PIP_CERT`）、GnuTLS `git`（`GIT_SSL_CAINFO`）、Node.js（`NODE_EXTRA_CA_CERTS`），以及 Java 和 NSS。

---

## 宿主工具资产与 UI 字体

下面这些 APK / Split 资产供宿主机工具、App UI 和宿主侧加速服务使用，不会挂载进容器的 `/mnt/asl/`（`<dataDir>` 下的解压与缓存路径归属见[存储布局](../../architecture/storage-layout.md)）：

| 资产载体 | 分包与消费者 |
|---|---|
| `assets/host/devtools` | 双架构（`x86_64` + `aarch64`）Fat APE 宿主 CLI（ZIP `STORED` 无压缩存储），归属 `split_devtools` 分包。通过 `DevToolsProvider` 的 `/host/devtools` 拉取，也可以访问 `/help` 查看本地化帮助：`adb shell -T content read --uri content://com.github.asl.rosetta.devtools/help` |
| `lib/arm64-v8a/libasl.erofs.fonts.so` | 宿主与容器同源共享的字体 EROFS 镜像：宿主 Compose UI 通过 `ErofsArchive` 直接映射读取，`:webui` 通过 `/__rosetta_fonts/` 对外提供，容器内通过 `HostFontImage` SPI 挂载 |
| `assets/inference/qnn/skel.tar.zst` | 归属 `split_inference_qnn` 分包，内含 7 份 Hexagon Skel 固实归档（`ZIP_STORED`）。运行时通过 `ByteHook` PLT Hook 和 `runtime/inference/rust` 按需将单个条目流式解压到只读密封 `memfd`，全程零落盘 |
| `assets/webui/*` · `assets/grpcjsb/bootstrap.js` · `assets/licenses/` | 宿主原生 WebUI 静态资产、WebView gRPC 桥接脚本与开源许可证归档 |
