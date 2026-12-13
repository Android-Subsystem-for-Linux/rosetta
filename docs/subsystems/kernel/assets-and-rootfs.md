# 运行期资产、`/mnt/asl/` 与 rootfs

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [decorfs](../storage/overview.md) · [映射文件](../ipc/executor-channel.md#映射文件协议与闲置缓存) · [术语表](../../guide/glossary.md)

**容器内看见的文件系统由调用方提供的 rootfs 与随 APK 打包的只读运行期资产（`assets/mnt/` → `/mnt/asl/`）两部分组成：core 不为普通程序内置安装逻辑，全部运行期静态载荷与空挂载点由 Bazel 统一打包并单次整树只读挂入容器。**

1. **调用方提供的 rootfs**：由 App、容器引擎（OCI 镜像层）或测试工具显式准备；core 不安装软件、不识别示例目录，也不为普通程序提供专用接口。
2. **随 APK 打包的只读运行期资产（`assets/mnt/` → `/mnt/asl/`）**：提供客体初始化程序、私有 glibc、`xta64` 兼容层、图形与桌面载荷、音频客户端配置模板以及运行期空挂载点目录。另有平级的 `assets/host/devtools` 供宿主机拉取 CLI。

---

## rootfs 是执行输入

```mermaid
flowchart TB
    Provider["调用方 / 容器引擎 / 测试夹具"] --> Root["已准备的 rootfs 目录或镜像层"]
    Root --> OCI["OCI root.path 或 SentryRole.Arguments.rootfs"]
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

容器引擎等调用方通过 `SentryRole.Arguments.rootfs`（格式同 containerd `CreateTaskRequest.rootfs`）传递镜像层挂载列表；非空时 OCI spec 的 `root.path` 不使用。因宿主无 `mount(2)` 权限，overlay 在 Sentry 内由 gVisor overlay 组装，每层都是普通的 decorfs 挂载：

| 挂载 | 组装方式 |
|---|---|
| `overlay`（`lowerdir=上层:…:底层`、可选 `upperdir=`、`workdir=`） | `upperdir` 为可写层，`lowerdir` 依次为只读层；无 `upperdir` 时整根只读。`workdir`/`index`/`userxattr` 无作用，其余未知选项报错 |
| `bind`（`ro`/`rw`/`rbind`） | 单个层目录直接作根 |

- **dentry 缓存**：overlay 保留 4096 个无引用 dentry（[`MaxCachedDentries`](../../development/forks.md#gvisor-补丁系列)），因为下层为不可变镜像快照、上层归本容器独占。真机（YAL-AL10，debug APK，dsh 镜像）对同目录 200 文件轮流 `stat` 由 77 µs 降至 13 µs，目录枚举每项由 9.4 µs 降至 2.0 µs。每个缓存 dentry 在命中该名字的每一层固定一个 decorfs dentry 与宿主 FD（Sentry `RLIMIT_NOFILE = 32768`）。
- **OCI whiteout**：App UID 无法创建 Linux overlayfs 用的 `0:0` 字符设备，删除 `X` 记为空普通文件 `.wh.X`，由启用 [`OCIWhiteouts`](../../development/forks.md#gvisor-补丁系列) 的 gVisor overlay 解释；不透明目录是 decorfs 属性表中的 `trusted.overlay.opaque`。
- **init 启动语义**：两种 rootfs 均与上游 runsc 一致：init 工作目录不存在时以 `0755` 创建，再按 `root.readonly` 设为只读；`process.args[0]` 不含 `/` 时按 `process.env` 的 `PATH` 查找。

---

## APK 资产树与 `/mnt/asl/` 整树只读挂载

APK 的 `assets/mnt/` 与容器 `/mnt/asl/` 保持 1:1 整树只读映射，分为 `opt/`（只读静态运行载荷）与 `run/`（运行期动态挂载点目录）。Sentry 在自己的源命名空间中将整个 `assets/mnt/` 只读挂到 `<dataDir>/assets/`，容器启动时单次只读 bind 到 `/mnt/asl/`，随后按顺序执行全部 OCI 挂载（开启音频或显示能力时直接覆盖 `/mnt/asl/run/{pulse,wayland,xdg}`）。OCI `bind` 源落在 `<dataDir>/assets/` 下且声明为只读时（例如 `--init` 绑定 `opt/init/tini`），直接从源命名空间只读挂入容器。

```mermaid
flowchart TB
    Core["guest/{glibc,xta64,init}<br/>opt/{glibc,xta64,init} + 空 run/*"] --> Bundle["Bazel //app:rosetta_*"]
    Media["guest/graphics + runtime/audio<br/>opt/graphics · opt/audio"] --> Bundle
    Bundle --> APK["APK assets/mnt/<br/>（STORED 不压缩）"] & Embed["standalone<br/>同源 embed.FS"]
    APK & Embed --> R["统一 Resources 接口"]
    R --> D["Sentry 源命名空间<br/>&lt;dataDir&gt;/assets"]
    D -->|"整树 1:1 只读挂载"| G["容器 /mnt/asl/<br/>opt/* + 纯空 run/*"]
    D -->|"opt/init/tini 只读 bind"| B["容器 /sbin/docker-init"]
    Host["宿主 Audio / Display<br/>socket + 可写 tmpfs"] -->|"按能力覆盖挂载"| Run["容器 /mnt/asl/run/<br/>{pulse,wayland,xdg}"]
```

### 客体载荷清单与 `.metadata` 权限判定

全部客体载荷统一由 Bazel 打包并汇入 APK（与 standalone `go:embed` 同源）：

| 路径 | 来源模块 | 内容与职责 |
|---|---|---|
| `opt/init/` | `//guest/init` | 经 SHA-256 校验的静态 ARM64 `krallin/tini` 与许可证（`--init` 只读 bind 到 `/sbin/docker-init`） |
| `opt/glibc/` | `//guest/glibc` | 供 `xta64` 使用的私有 AArch64 glibc、`ld-linux-aarch64.so.1`、`libgcc_s.so.1`、许可证与 `SHA256SUMS` |
| `opt/xta64/` | `//guest/xta64` | `boot`、Box64 配置、许可证与 `SHA256SUMS` |
| `opt/graphics/` | `//guest/graphics`（随 `runtime/display/android` 引入） | Linux ARM64 图形与桌面闭包：`bin/`（`asl-guest-agent`、`asl-desktop-session`）、`lib/`（标准 SONAME 符号链接）、`lib/private/`（`libasl-*`/gfxstream/MobileGlues/基础依赖）、`lib/zink/`（Mesa Zink）、`lib/dri/`（`asl_drv_video.so`）、`lib/xta64/`（Box64 图形闭包）、`share/`（`@harmonyos_sans` 字库、KWin/IBus/GNOME Shell 桥接资产）、Vulkan ICD JSON 与 `SHA256SUMS`；完整库清单见[客体渲染栈](../media/rendering.md) |
| `opt/audio/` | `//runtime/audio/android` | ALSA 与 PipeWire 客户端只读配置模板 |
| `run/{pulse,wayland,xdg}/` | `//runtime/core/sentry/assets:mnt`（`bundle_tree.empty_dirs`） | 仅含 `{}` 隐身 `.metadata`，由 `decorfs` 物化为 `0555` 只读纯空挂载点目录 |

最终 APK 对整个 `assets/mnt/` 子树逐文件使用 ZIP `STORED`（不压缩）存储。由于 APK assets 与 `embed.FS` 均不保留 POSIX 权限位或符号链接，每个需要声明可执行位、符号链接或空挂载点的目录在构建期自动生成隐身 `.metadata`（UTF-8 JSON，支持 `executables` 数组与 `symlinks` 映射）：

- `.metadata` 对容器外部完全隐身（`readdir`/`stat`/`open`/`readlink` 均返回 `ENOENT`）；
- 含未知字段、不存在目标或同名冲突时挂载直接失败；
- 权限规则：目录 `0555`、`executables` 显式列出的文件 `0555`、`symlinks` 显式声明的项 `S_IFLNK | 0777`、其余普通文件一律 `0444`。

### `Resources` 接口、AppFuse 零拷贝与匿名副本回退

| 操作 | 契约 |
|---|---|
| `ReadDir(name)` | 枚举直接子项名称、原始模式与长度（Android 走 `AssetManager.list` / `openFd`） |
| `ReadFile(name)` | 进程内读取小资源字节（如 `.metadata`，Android 走 NDK `AAssetManager_open`，不走 Supervisor AppFuse） |
| `OpenFD(name)` | 交付可读、可共享映射的文件 FD，逻辑偏移从 0 开始，调用方接管所有权 |

```mermaid
sequenceDiagram
    participant S as Sentry / decorfs
    participant U as Supervisor
    participant K as Android 内核
    participant E as executor
    S->>U: 首次打开 inode，经 IWorkerHost.openAssetFd 请求 FD
    opt Supervisor 首次见到该文件
        U->>K: 用 AssetFileDescriptor 注册只读 AppFuse 代理
        K-->>U: 原始 proxy FD
        U->>K: PROT_READ + MAP_SHARED 试映射一页并解除
        alt 映射成功
            Note over U: 保留代理 FD 至进程退出
        else AppFuse 不可用或拒绝映射
            U->>U: 复制到 cacheDir/asset-fd/，打开后立即 unlink
            Note over U: 保留匿名副本 FD
        end
    end
    U-->>S: AIDL 返回 dup，接收端 detachFd
    S->>E: 捐出同一 inode 的 FD
    E->>K: 映射资源
```

- **AppFuse 优先与单次判定**：Supervisor（与 `:workerN` 同 UID、同 SELinux 域）首次打开文件时注册 AppFuse 只读代理并试映射一页确认可用；若 `StorageManager` 不可用或映射返回 `EACCES`/`EPERM`/`ENODEV`/`EOPNOTSUPP`/`ENOSYS`，则复制到 `<cacheDir>/asset-fd/` 打开后立即 `unlink`（Supervisor 每次启动先清理该目录）。成功打开的原件 FD 由 Supervisor 缓存至进程退出，跨 Sentry/executor 共享同一内核 inode 页缓存。
- **standalone 模式**：从同源 `embed.FS` 流式写入匿名 memfd。
- **子系统覆盖挂载**：容器启用音频（`dev.rosetta.audio=true`）或显示（`dev.rosetta.display=true`）时，引擎在预创建的 `/mnt/asl/run/{pulse,wayland,xdg}` 上覆盖挂载宿主 socket 与可写 `tmpfs`（当同时挂载 `wayland/` 与 `xdg/` 时，Sentry 自动在 `xdg/` 内建 `wayland-0 -> ../wayland/wayland-0` 符号链接并持 `wayland-0.lock` 独占 BSD `flock`）。具体协议与客户端配置见[音频子系统](../media/audio.md)与[显示与图形架构](../media/architecture.md)。
- **checkpoint 兼容**：checkpoint 一并保存源命名空间、容器挂载与资源名，恢复后从同次构建的 `Resources` 重新取得数据 FD。

---

## 宿主工具资产（`assets/host/devtools`）

`assets/host/` 是与 `mnt/` 平级的宿主工具树，仅包含单一双架构（`x86_64` + `aarch64`）跨平台 Fat APE 可执行文件 `assets/host/devtools`（由 `//devtools/cli:devtools` 基于 `cosmo-python` 重打包，Deflate 压缩打入 APK，不进入 `assets/mnt/`、`go:embed` 或容器 `/mnt/asl/`）。

`DevToolsProvider`（`:supervisor` 进程）提供三条路由：

- `/host/devtools`：经 `AssetManager.open` 流式写入新管道供宿主机拉取（无缓存 FD 或暂存文件；Windows 拉取后另存为 `devtools.exe`）；
- `/attach/<port>/<token>`：runsc 接入握手，见[启动握手与流协议](../devtools/protocol.md)；
- `/help`：按设备语言返回 `devtools/android` 字符串资源 `devtools_provider_help`：

```sh
adb shell -T content read --uri content://com.github.rosetta.app.devtools/help
```
