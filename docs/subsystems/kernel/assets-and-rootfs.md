# 运行期资产、`/mnt/asl/` 与 rootfs

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [decorfs](../decorfs/overview.md) · [映射文件](../ipc/executor-channel.md#映射文件协议与闲置缓存) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/core/go/mountspec/` · `runtime/core/go/sentry/assets/` · `runtime/core/kotlin/` · `guest/` · `tools/erofs-packer/`

**容器内看见的文件系统由调用方提供的 rootfs 与随 APK 打包的只读运行期资产镜像（`assets/mnt.erofs` → `/mnt/asl/`）两部分组成：core 不为普通程序内置安装逻辑，全部运行期静态载荷与空挂载点由 Bazel 在构建期打包为单一无压缩 16 KiB 块 EROFS 镜像，并由未修改上游 gVisor `fsimpl/erofs` 只读挂入容器。**

1. **调用方提供的 rootfs**：由 App、容器引擎（OCI 镜像层）或测试工具显式准备；core 不安装软件、不识别示例目录，也不为普通程序提供专用接口。
2. **随 APK 打包的只读运行期资产镜像（`assets/mnt.erofs` → `/mnt/asl/`）**：提供客体初始化程序、私有 glibc、`xta64` 兼容层、图形与桌面载荷、音频客户端配置模板以及运行期空挂载点目录。另有平级的 APK 资产（`assets/host/devtools`、`assets/fonts/harmonyos-sans/`、`assets/ui-image.{tar,json}`、`assets/bridge.js` 与 `assets/licenses/`）供宿主机工具与 App UI 使用，不进入容器 `/mnt/asl/`。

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

## EROFS 镜像与 `/mnt/asl/` 只读挂载

构建期由通用规则 `erofs_image`（`bazel/rules/erofs_image.bzl`）调用 `//tools/erofs-packer`（基于官方纯 Go 库 `github.com/erofs/go-erofs`），将各模块声明的 `erofs_layer` 载荷与空运行期挂载点打包为确定性、无压缩、**16 KiB 块大小**（`blkszbits = 14`，兼容 4 KiB 与 16 KiB 页 Android 设备）的单一镜像 `mnt.erofs`，以 ZIP `STORED` 存入 APK 的 `assets/mnt.erofs`。POSIX 权限位（目录 `0555`、显式可执行文件 `0555`、其余普通文件 `0444`）、真实符号链接（`S_IFLNK | 0777`）与纯空挂载点目录原生编码在 EROFS inode 中，无需任何 `.metadata` 约定文件或宿主解包。

```mermaid
flowchart TB
    Core["guest/{glibc,xta64,init}<br/>erofs_layer + 空 run/*"] --> EmbedPack["//runtime/core/go/sentry/assets:mnt_erofs<br/>（go-erofs · 16 KiB 块 · 无压缩）"]
    Core --> AppPack["//app:mnt_erofs<br/>（含图形与音频扩展层）"]
    Media["guest/{graphics,codec} + runtime/audio<br/>erofs_layer"] --> AppPack
    AppPack --> APK["APK assets/mnt.erofs<br/>（ZIP STORED）"]
    EmbedPack --> Embed["standalone<br/>同源 go:embed"]
    APK & Embed --> R["Resources.OpenImageFD()<br/>偏移 0 单一 FD"]
    R --> EROFS["Sentry 未修改上游<br/>fsimpl/erofs 挂载"]
    EROFS -->|"只读挂载"| G["容器 /mnt/asl/<br/>opt/* + 纯空 run/*"]
    EROFS -->|"opt/init/tini 只读 bind"| B["容器 /sbin/docker-init"]
    Host["宿主 Audio / Display<br/>socket + 可写 tmpfs"] -->|"按能力覆盖挂载"| Run["容器 /mnt/asl/run/<br/>{pulse,display,xdg}"]
```

### 客体载荷清单

全部客体载荷统一由 Bazel 经 `erofs_layer` / `erofs_image` 汇入 `mnt.erofs`：standalone 镜像 `//runtime/core/go/sentry/assets:mnt_erofs` 只含核心三层与空 `run/` 目录，APK 镜像 `//app:mnt_erofs` 共包含 **6 层**（额外纳入图形、编解码与音频层）：

| 镜像内路径 | 来源模块 | 内容与职责 |
|---|---|---|
| `opt/init/` | `//guest/init:payload` | 经 SHA-256 校验的静态 ARM64 `krallin/tini` 与许可证（`--init` 只读 bind 到 `/sbin/docker-init`） |
| `opt/glibc/` | `//guest/glibc:payload` | 供 `xta64` 使用的私有 AArch64 glibc、`ld-linux-aarch64.so.1`、`libgcc_s.so.1`、许可证与 `SHA256SUMS` |
| `opt/xta64/` | `//guest/xta64:payload` | `boot`、Box64 配置、许可证与 `SHA256SUMS` |
| `opt/graphics/` | `//guest/graphics:payload`（随 `//app:mnt_erofs` 引入） | Linux ARM64 图形与桌面闭包：`bin/`（`asl-guest-agent`、`asl-desktop-session`）、`lib/`（标准 SONAME 原生符号链接）、`lib/private/`（`libasl.graphics.{egl,gbm,vulkan}.so`/gfxstream/MobileGlues/基础依赖）、`lib/zink/`（Mesa Zink）、`lib/xta64/`（Box64 ARM64 图形闭包）、`share/`（KWin/IBus/GNOME Shell 桥接资产）、Vulkan ICD JSON 与 `SHA256SUMS`；完整库清单见[客体渲染栈](../display/rendering.md) |
| `opt/codec/` | `//guest/codec:payload`（随 `//app:mnt_erofs` 引入） | 独立客体 VA-API 硬件编解码驱动 `lib/dri/asl_drv_video.so`（同时支持 `/dev/video32` 硬解与 `/dev/video33` 硬编）、许可证与 `SHA256SUMS`，见[硬件视频编解码](../media/codec.md) |
| `opt/audio/` | `//guest/audio:payload`（随 `//app:mnt_erofs` 引入） | ALSA 与 PipeWire 客户端只读配置模板 |
| `run/{display,pulse,xdg}/` | `erofs_image.empty_dirs` | 原生 `0555` 只读纯空挂载点目录 |

### `Resources` 接口、AppFuse 单 FD 交付与回退

容器 `/mnt/asl` 挂载路径常量与 `SourcePath` 独立定义于零依赖、零 `embedsrcs` 的 `runtime/core/go/mountspec`（供 `runtime/engine/go` 与 `runtime/core/go/sentry` 共用，避免引擎或其测试触发 EROFS 镜像构建与嵌入）；`runtime/core/go/sentry/assets` 负责 EROFS `Resources`/`ResourceManager` 与 standalone `mnt_erofs` 嵌入，对外仅暴露单一方法 `OpenImageFD() (int, error)`，向 Sentry 交付偏移从 0 开始、可读且可共享映射的 `mnt.erofs` 文件描述符（调用方接管所有权，随后由 `boot.mountResourceImage` 移交未修改上游 `fsimpl/erofs`）：

```mermaid
sequenceDiagram
    participant S as Sentry / boot
    participant U as AssetFileProvider（:boss）
    participant K as Android 内核
    participant E as executor
    S->>U: 启动内核时请求一次 ContentProvider.openFile("mnt.erofs", "r")
    opt 首次打开 mnt.erofs
        U->>K: 用 AssetFileDescriptor 注册只读 AppFuse 代理
        K-->>U: 原始 proxy FD（偏移 0）
        U->>K: PROT_READ + MAP_SHARED 试映射一页并解除
        alt 映射成功
            Note over U: 保留代理 FD 至进程退出并回收 cache/asset-fd/
        else AppFuse 不可用或拒绝映射
            U->>U: 校验 cacheDir/asset-fd/<apkTag>/ 缓存，不一致则 AtomicFile 原子写入并清旧
            Note over U: 复用持久化缓存文件只读 FD
        end
    end
    U-->>S: ContentProvider 返回 dup，接收端 detachFd
    S->>S: VFS.MountDisconnected(erofs, ifd=fd)
    S->>E: 映射容器内 /mnt/asl/* ELF/SO 时捐出单一 EROFS 镜像 FD
    E->>K: 直接按镜像内偏移 mmap
```

- **AppFuse 优先与单次判定**：`AssetFileProvider`（归属 `runtime/core/kotlin`，声明 `android:process=":boss"` 以复用唯一 FGS 生命周期避免 Android 14+ Cached App Freezer 冻结 AppFuse 读取循环，与 `framework/process` 完全解耦）首次打开 `mnt.erofs` 时注册 AppFuse 只读代理并试映射一页确认可用（可用时顺手回收 `<cacheDir>/asset-fd/`）；若 `StorageManager` 不可用或映射返回 `EACCES`/`EPERM`/`ENODEV`/`EOPNOTSUPP`/`ENOSYS`，则按安装 APK（含 split APK）的 `stat` 元数据指纹与资产长度校验 `<cacheDir>/asset-fd/<apkTag>/` 下的持久化缓存，命中直接只读复用，不一致或缺失时经 `androidx.core.util.AtomicFile` 原子写入并清理旧版本目录。成功打开的原件 FD 缓存至 `:boss` 进程退出，跨全部 Sentry/executor 共享唯一内核 inode 与页缓存，整个进程生命周期仅消耗一个跨进程 FD。
- **零补丁上游 EROFS 挂载**：`boot.New` 以 `ifd=<fd>` 与固定 `checkpoint.ResourceID` 创建只读断开挂载 `r.resourceMount`；容器构建挂载命名空间时将其只读挂入 `/mnt/asl`，并在 OCI `bind` 源落在 `<dataDir>/assets/...` 且声明 `ro` 时（例如 `--init` 绑定 `opt/init/tini` 到 `/sbin/docker-init`）直接从 `r.resourceMount` 派生只读子挂载。当镜像 FD 位于 AppFuse（`FUSE_SUPER_MAGIC`）时，上游 `fsimpl/erofs` 自动对 `read()` 走 `pread`、对 ELF/SO 装载走 `mmap`。
- **standalone 模式**：从同源 `go:embed mnt.erofs` 写入匿名 memfd。
- **子系统覆盖挂载**：容器启用音频（`dev.asl.audio=true`）或显示（`dev.asl.display=true`）时，引擎在预创建的 `/mnt/asl/run/{pulse,display,xdg}` 上覆盖挂载宿主 socket 与可写 `tmpfs`。具体协议与客户端配置见[音频子系统](../media/audio.md)与[显示架构](../display/architecture.md)。
- **checkpoint 兼容**：上游 `fsimpl/erofs` 通过 `InternalFilesystemOptions.UniqueID` 参与状态保存；`boot.Restore` 重新调用 `resources.OpenImageFD()` 经 `vfs.CtxRestoreFilesystemFDMap` 交回新 FD（gVisor 校验 SuperBlock 一致），并在加载完成后从 `/mnt/asl` 恢复 `r.resourceMount`。

---

## 宿主工具资产与 UI 字体

- **`assets/host/devtools`**：与 `mnt.erofs` 平级的宿主工具，包含单一双架构（`x86_64` + `aarch64`）跨平台 Fat APE 可执行文件（由 `//devtools/python/cli:devtools` 基于 `cosmo-python` 重打包，ZIP `STORED` 不二次压缩打入 APK，不进入 `mnt.erofs`、`go:embed` 或容器 `/mnt/asl/`）。
- **`assets/fonts/harmonyos-sans/`**：仅包含 Android Compose UI 与 Arcane WebUI 实际使用的 6 个 HarmonyOS Sans / HarmonyOS Sans SC 字重 `.ttf` 文件（SC Regular/Medium/Bold 与 3 个 Italic，APK 内 DEFLATE 压缩；许可证位于 `assets/licenses/app/harmonyos-sans-LICENSE.txt`），不进入 `mnt.erofs` 或容器。
- **其余 App 资产**：`assets/ui-image.{tar,json}`（ZIP `STORED`，内置 `rosetta/ui` OCI 控制台镜像）、`assets/bridge.js`（WebView 同源桥接脚本）与 `assets/licenses/`（第三方开源许可证归档）。

`DevToolsProvider`（`:boss` 进程）提供三条路由：

- `/host/devtools`：经 `AssetManager.open` 流式写入新管道供宿主机拉取（无缓存 FD 或暂存文件；Windows 拉取后另存为 `devtools.exe`）；
- `/attach/<port>/<token>`：runsc 接入握手，见[启动握手与流协议](../devtools/protocol.md)；
- `/help`：按设备语言返回 `devtools/kotlin` 字符串资源 `devtools_provider_help`：

```sh
adb shell -T content read --uri content://com.github.asl.rosetta.devtools/help
```
