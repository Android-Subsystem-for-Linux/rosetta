# 运行期资产、`/mnt/asl/` 与 rootfs

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [存储布局](../../architecture/storage-layout.md) · [decorfs](../decorfs/overview.md) · [映射文件](../ipc/executor-channel.md#映射文件协议与闲置缓存) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/container/go/mountspec/` · `framework/container/kotlin/` · `runtime/sentry/go/assets/` · `runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/go/pkg/sentry/fsimpl/hostfonts/` · `runtime/sentry/kotlin/` · `framework/foundation/` · `guest/` · `app/fonts/` · `tools/erofs-packer/`

**容器内文件系统由四部分拼装：调用方提供的 rootfs、构建期打包为无压缩 16 KiB EROFS 的 `/mnt/asl/opt/*` 只读运行期镜像，以及按需挂载的 Android 系统/宿主字体与 CA 根证书。** 运行时不内置普通软件安装逻辑；全部只读 EROFS 镜像套固定 16 KiB 只读 ELF64 头存入 APK/Split `lib/arm64-v8a/libasl.erofs.{name}.so`（绝不 `dlopen`），由 `SentryService` 进程内直接交付共享切片 FD 并懒挂入 `/mnt/asl/`，实现零 AppFuse 与零解包落盘。

```mermaid
flowchart TB
    Root["调用方 rootfs（OCI 目录或镜像层）"] --> DecorFS["Sentry decorfs + gVisor overlay"]
    Images["APK/Split 只读 EROFS 载体：libasl.erofs.{core,features.*,fonts}.so"] --> Pool["SentryService · AssetSlices.Pool（16 KiB 直映切片或按指纹回退）"]
    Pool --> EROFS["gVisor fsimpl/erofs（进程级 erofsMounts 缓存）"]
    SysFonts["Android ASystemFontIterator · fsimpl/hostfonts（零常驻 FD）"] --> Skel["容器 /mnt/asl/（0555 tmpfs 只读骨架）"]
    CA["AndroidCAStore · 原子热更新只读 tmpfs"] --> Skel
    EROFS -->|"预挂 core + 按标签懒挂 features/fonts"| Skel
    HostRun["宿主音频 · 图形 · 推理套接字与 tmpfs"] --> Skel
    DecorFS & Skel --> VFS["容器 VFS · 标准 execve 与 ELF 装载"]
```

---

## rootfs 是执行输入

| 层次 | 职责边界 |
|---|---|
| App / 容器引擎 / 测试工具 | 显式准备 rootfs 目录或 OCI 镜像层（如测试工具使用构建期拉取的 `@guest_busybox`，正式 APK 不自带 BusyBox） |
| Sentry / `decorfs` | 仅按标准 OCI root/bind 挂载，不按路径安装、补齐或覆盖普通程序 |
| Sentry / VFS | 执行标准 Linux 文件操作、权限与 ELF 装载，不识别程序来源 |

### 分层 rootfs

容器引擎通过 `SentryArguments.rootfs` 传递镜像层列表（非空时忽略 OCI `root.path`）。因 Android 宿主无 `mount(2)` 权限，overlay 在 Sentry 内由 gVisor overlay 组装，各层均为 `decorfs` 挂载：

| 挂载类型 | 组装语义 |
|---|---|
| `overlay`（`lowerdir=上:…:下`、可选 `upperdir=`、`workdir=`） | `upperdir` 为可写层，`lowerdir` 依次为只读层；无 `upperdir` 时整根只读；`workdir`/`index`/`userxattr` 无作用，未知选项报错 |
| `bind`（`ro`/`rw`/`rbind`） | 单目录直接作根 |

- **dentry 缓存与 OCI whiteout**：overlay 保留 4096 个无引用 dentry（配合下层 `decorfs` `Exclusive` 缓存，详见 [decorfs 内部架构](../decorfs/internals.md#原生-vfs-实现与-exclusive-缓存)，Sentry `RLIMIT_NOFILE = 32768`）。因 App UID 无法建 `0:0` 字符设备，删除记为 `.wh.{name}` 普通文件由 `OCIWhiteouts` 解释（见[子模块补丁](../../development/forks.md)），不透明目录记为 `trusted.overlay.opaque` xattr。
- **init 启动语义**：与上游 `runsc` 一致——init 工作目录不存在时以 `0755` 创建，再按 `root.readonly` 设只读；`process.args[0]` 不含 `/` 时按 `PATH` 查找。

---

## 多 EROFS 镜像与 `/mnt/asl/` `0555` 动态只读骨架

- **构建期打包**：`erofs_image`（`//tools/erofs-packer`）生成确定性、无压缩、**16 KiB 块大小**（`blkszbits = 14`，同时兼容 4 KiB 与 16 KiB 页设备）的原始 EROFS 镜像，直接编码 POSIX 权限（目录与可执行文件 `0555`、其余 `0444`）与真实符号链接。配套 `erofs_elf_so` 加装固定 16 KiB 只读 AArch64 `ET_DYN` ELF64 头与 `PT_NOTE`（`ASL_EROFS`），经 `zipalign -P 16 4` 与 AAB `PAGE_ALIGNMENT_16K` 存入 `lib/arm64-v8a/libasl.erofs.{dotted}.so`（严禁 `assets/**/*.erofs` 残留）。
- **动态只读骨架**：挂载命名空间装配时，Sentry 在 `/mnt/asl` 建内部 `0555` `tmpfs` 骨架并只读绑定 `core.erofs` 的 `opt/{glibc,init,xta64}`（`--init` 只读 bind 到 `/sbin/docker-init`），再按 `spec.Annotations` 懒挂特征镜像与共享字体，待 `spec.Mounts` 挂完 `/mnt/asl/run/{pulse,graphics,inference,xdg}` 后调用 `SetMountReadOnly` 封口骨架（不影响可写子挂载如 `/mnt/asl/run/xdg`）。

### 客体载荷与共享字体镜像清单

| 逻辑名 / `.so` 载体 | 容器挂载点 | 开启条件与内容职责 |
|---|---|---|
| `core.erofs` / `libasl.erofs.core.so` | `/mnt/asl/opt/{init,glibc,xta64}` | 始终预挂：静态 ARM64 `tini`、私有 AArch64 glibc/`ld-linux`/`libgcc_s`、`xta64` 载荷及 Wine PE DLL（`asl.xtajit64.dll`、`asl.xtajit.dll`） |
| `features/graphics.erofs` / `libasl.erofs.features.graphics.so` | `/mnt/asl/opt/graphics` | `dev.asl.graphics=true` 或 `virtgpu.socket` 时懒挂：`asl-guest-agent`、`asl-desktop-session`、客体图形驱动与 ICD JSON（见[客体渲染栈](../graphics/rendering.md)） |
| `features/codec.erofs` / `libasl.erofs.features.codec.so` | `/mnt/asl/opt/codec` | 仅根容器且编解码激活时懒挂：客体 VA-API 驱动 `lib/dri/libasl.codec.vaapi.so` 及 `asl_drv_video.so` 符号链接（见[硬件编解码](../media/codec.md)） |
| `features/audio.erofs` / `libasl.erofs.features.audio.so` | `/mnt/asl/opt/audio` | `dev.asl.audio=true` 时懒挂：ALSA 与 PipeWire 客户端只读配置模板 |
| `features/inference.erofs` / `libasl.erofs.features.inference.so` | `/mnt/asl/opt/inference` | `dev.asl.inference=true` 或 `inference.socket` 时懒挂：KServe v2 推理接入上下文指南（见[加速推理](../inference/overview.md)） |
| `fonts.erofs` / `libasl.erofs.fonts.so` | `/mnt/asl/opt/fonts/host/bundled` | `dev.asl.fonts=true`（或显示开启且未禁字体）按 `HostFontImage` SPI 懒挂：`HarmonyOS Sans SC`（6 字重）、`JetBrains Mono Variable` 与 `60-asl-host-fonts.conf`；同源供宿主 UI 读取 |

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
        H->>K: 16 KiB 对齐偏移探测 PROT_READ + MAP_SHARED
        alt 直映成功
            Note over H: 缓存切片至 SentryService.onClose() 并清理 cache/asset-fd/
        else 重压缩 · 未对齐或拒绝映射
            H->>H: 按文件指纹原子提取纯 EROFS 载荷至 cache/asset-fd/ 并返回偏移 0
        end
    end
    H-->>S: dup 返回 AssetSlice(fd, offset, length)
    S->>S: VFS.MountDisconnected(erofs, ifd, ioff, isize, UniqueID=name)
    S->>E: 映射 /mnt/asl/* 时叠加 BaseOffset() 并交付 FD
    E->>K: 直接按 APK/SO 偏移 mmap（零 AppFuse 零落盘）
```

- **单源路径常量与零依赖接口**：容器挂载常量统一在 `framework/container/go/mountspec`；`runtime/sentry/go/assets` 提供 `OpenImage(name) -> (fd, offset, length)`，交由 gVisor `fsimpl/erofs` `OpenImageRange` 挂载并在 `Runtime.erofsMounts` 按进程缓存复用。`standalone`/测试模式通过 `assets.NewMemory` 写入匿名 memfd（偏移 0）。
- **直映解析与回退**：`framework/foundation/kotlin/io` 的 `ApkErofsLocator` + `AssetSlices` 委托 `libasl.foundation.jni.so`（基于 Rust `zip` + `goblin`，零 `unsafe`）解析 `nativeLibraryDir` 或按指纹缓存的 APK/Split `ZIP_STORED` 索引（支持 ZIP64 与 `ASL_EROFS` `PT_NOTE`，遇未命中重查 `liveApplicationInfo`，非 `ZIP_STORED` 直接抛 `IOException`），在切片偏移处探测 `MAP_SHARED`；仅当未页对齐或 `mmap` 受限时原子提取纯 EROFS 载荷至 `cache/asset-fd/`（布局见[存储布局](../../architecture/storage-layout.md)）。
- **宿主复用（`ErofsArchive`）**：`libasl.foundation.jni.so` 基于纯 Rust `erofs-rs 0.3.0` 提供无锁 `pread` 与平面区间零拷贝 `FileChannel.map`，支撑宿主 Compose `AppFonts` 与 `:webui` `/__rosetta_fonts/` 同源读取 `fonts.erofs`。
- **Checkpoint 兼容**：各 EROFS 镜像按 `imageName` `UniqueID` 保存并在 restore 时重开最新切片偏移，详见 [checkpoint 与 restore](checkpoint.md)。

---

## 系统与宿主字体只读共享

容器声明 `dev.asl.fonts=true`（或开启图形显示且未设 `dev.asl.fonts=false`，共享网络子容器可独立开关）时，Sentry 挂载 `/mnt/asl/opt/fonts` 并注入 `FONTCONFIG_FILE=/mnt/asl/opt/fonts/fonts.conf`（不覆写已有值）：

| 挂载点 | 数据源与实现边界 |
|---|---|
| `/mnt/asl/opt/fonts/system` | Android 侧经 NDK `ASystemFontIterator`（API 29+）枚举 `/system/fonts` 与 `/data/fonts/files`（按 `(dev, ino)` 去重，优先动态更新字体保留规范基名）；Sentry 薄只读 `fsimpl/hostfonts` 进程内复用、**零常驻宿主 FD**，打开时按需 `open(O_RDONLY)` 并零拷贝直映宿主页缓存 |
| `/mnt/asl/opt/fonts/host/{id}` | 通过中立 SPI `HostFontImage`（`HostFontImageRegistry`）发现提供者，由 Sentry 复用 `ensureErofsMountLocked` 懒挂；Rosetta 在 `app/base` 注册 `fonts.erofs` 至 `bundled` |
| `/mnt/asl/opt/fonts/fonts.conf` | Sentry 动态生成的 `0444` 配置：通过 `<include ignore_missing="yes">/etc/fonts/fonts.conf</include>` 保留容器自有字体，引入宿主与系统目录并配置可写 `<cachedir>` 兼容只读根 |

---

## 系统与用户 CA 根证书只读同步

容器显式声明 `dev.asl.ca-certs=true`（缺省 `false`，主/子容器均可独立开关）时，Sentry 将宿主 Android 信任库投影到 `/mnt/asl/run/ssl/ca-certificates.crt` 并注入 `SSL_CERT_FILE`（不覆写已有值）；启用时禁止 OCI `spec.Mounts` 覆盖 `/mnt/asl/run/ssl` 及其祖先/子路径。

- **采集与热更新**：`AndroidCaCertStore` 经公开 `KeyStore.getInstance("AndroidCAStore")` 读取系统、Conscrypt APEX 与用户安装根证书（排除已停用 CA，去重排序输出 RFC 7468 PEM，有效数为 0 报错）。`SentryService` 监听 `ACTION_TRUST_STORE_CHANGED` 合并去重后调用 `Sentry.UpdateCACerts`；内核经临时可写挂载写入 `.ca-certificates.crt.tmp` 再 `RenameAt` 原子替换只读 `tmpfs` 文件（已打开旧 FD 保持旧快照不撕裂，完整支持 [checkpoint 与 restore](checkpoint.md)）。
- **生态覆盖边界**：OpenSSL 系工具（`curl`/`apk`/`wget`/OpenSSL `git`）、Go `crypto/x509`、Rust `openssl`/`rustls-native-certs` 与 Python `ssl` 直接读取 `SSL_CERT_FILE`；Debian `apt`（`Acquire::https::CaInfo`）、自带 `certifi` 的 `requests`/`pip`（`REQUESTS_CA_BUNDLE`/`PIP_CERT`）、GnuTLS `git`（`GIT_SSL_CAINFO`）、Node.js（`NODE_EXTRA_CA_CERTS`）与 Java/NSS 需显式配置指向该路径。

---

## 宿主工具资产与 UI 字体

以下 APK/Split 资产服务于宿主机工具、App UI 与宿主侧加速服务，不挂载至容器 `/mnt/asl/`（`<dataDir>` 解压/缓存路径所有权见[存储布局](../../architecture/storage-layout.md)）：

| 资产载体 | 分包与消费者 |
|---|---|
| `assets/host/devtools` | 双架构（`x86_64` + `aarch64`）Fat APE 宿主 CLI（ZIP `STORED`），归属 `split_devtools`；经 `DevToolsProvider` `/host/devtools` 拉取（`/help` 查看本地化帮助：`adb shell -T content read --uri content://com.github.asl.rosetta.devtools/help`） |
| `lib/arm64-v8a/libasl.erofs.fonts.so` | 宿客同源字体 EROFS；宿主 Compose 经 `ErofsArchive` 直映，`:webui` 经 `/__rosetta_fonts/` 提供，客体经 `HostFontImage` SPI 挂载 |
| `assets/inference/qnn/skel.tar.zst` | `split_inference_qnn` 携带的 7 份 Hexagon Skel 固实归档（`ZIP_STORED`），经 `ByteHook` PLT Hook 与 `runtime/inference/rust` 按需单条目流式解压至只读密封 `memfd`，全程零落盘 |
| `assets/webui/*` · `assets/grpcjsb/bootstrap.js` · `assets/licenses/` | 宿主原生 WebUI 静态资产、WebView gRPC 桥与开源许可证归档 |
