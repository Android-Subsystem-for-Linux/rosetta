# 资源目录与 guest 挂载

[文档目录](../README.md) · [rootfs](rootfs.md) · [映射文件](../ipc/mapping-files.md) · [术语表](../guide/glossary.md)

APK 的 `assets/mnt/` 与容器 `/mnt/asl/` 保持 1:1 整树只读映射，分为两棵子树：`opt/`（`audio/`、`glibc/`、`graphics/`、`init/`、`xta64/` 等只读静态运行载荷）与 `run/`（`pulse/`、`wayland/`、`xdg/` 运行期动态挂载点目录，构建期通过 `bundle_tree.empty_dirs` 写出仅含 `{}` 的隐身 `.metadata` 占位，由 `decorfs` 物化为 `0555` 只读纯空目录）。需要声明可执行位或符号链接的目录同样在构建期附带隐身 `.metadata` 文件（只由 `decorfs` 内部消费，对外完全隐身）。Sentry 在自己的源命名空间中把整个 `assets/mnt/` 只读挂到 `<dataDir>/assets/`。下文用 `<filesDir>` 表示 `<dataDir>/files`。容器启动时，Sentry 单次将 `<dataDir>/assets/` 只读 bind 到容器 `/mnt/asl/`，随后按原顺序执行全部 OCI 挂载（开启音频或显示能力时直接覆盖在预创建的 `/mnt/asl/run/{pulse,wayland,xdg}` 空目录挂载点上）。新组件的文件只要进入 `assets/mnt/` 就自动出现在 `/mnt/asl/` 对应相对路径下，不需要新增挂载代码。OCI `bind` 挂载的源路径落在 `<dataDir>/assets/` 下且声明为只读时（例如 `--init` 绑定的 `opt/init/tini`），同样从源命名空间直接只读挂入容器。用户程序和依赖由调用方放入 [rootfs](rootfs.md)。

```mermaid
flowchart LR
    Core["guest/{glibc,xta64,init} + empty_dirs<br/>opt/{glibc,xta64,init}/ 与 run/{pulse,wayland,xdg}/"] --> Bundle["Bazel //app:rosetta_*"]
    Graphics["guest/graphics<br/>opt/graphics/"] --> Bundle
    Audio["runtime/audio<br/>opt/audio/"] --> Bundle
    Bundle --> APK["APK assets/mnt/"]
    Bundle --> Embed["standalone 的 embed.FS"]
    APK --> R["Resources"]
    Embed --> R
    R --> D["Sentry 源命名空间<br/>&lt;dataDir&gt;/assets"]
    D -->|"整树 1:1 只读挂载"| G["容器 /mnt/asl/<br/>opt/* + 纯空 run/*"]
    D -->|"opt/init/tini 只读 OCI bind"| B["容器 /sbin/docker-init"]
    Host["宿主 Audio/Display socket + tmpfs"] -->|"按能力覆盖挂载"| Run["容器 /mnt/asl/run/{pulse,wayland,xdg}"]
```

## 打包、枚举与执行权限判定

全部客体载荷统一由 Bazel 打包并汇入最终 APK（与 standalone `go:embed` 共用同一来源）：

- `opt/init/`：经 SHA-256 校验的 `krallin/tini` 静态 ARM64 可执行文件 `tini` 与许可证（`--init` 由 Sentry 从源命名空间只读 bind 到容器 `/sbin/docker-init`）；
- `opt/glibc/`：供 `xta64` 使用的私有 AArch64 glibc、动态加载器 `ld-linux-aarch64.so.1`、`libgcc_s.so.1`、许可证与 `SHA256SUMS`；
- `opt/xta64/`：`guest/xta64` 构建的 `boot`、Box64 配置、许可证与 `SHA256SUMS`；
- `opt/graphics/`（随 `:sys:display` 引入）：`guest/graphics` 交叉编译并校核的 Linux ARM64 图形载荷（`lib/` 仅含 `.metadata` 物化的标准 SONAME 符号链接；`lib/private/` 隔离 `libasl-egl.so`/`libasl-gbm.so`/`libasl-gles.so`/`libasl-vulkan.so`/`libmobileglues.so`/7 个 gfxstream 客体库/`libc++.so.1` 与回退 `libwayland-client.so.0`/`libffi.so.8`；`lib/zink/`、`lib/dri/` 与 `lib/xta64/` 承载 Mesa Zink、`asl_drv_video.so` 与 Box64 图形运行库闭包；`bin/asl-desktop-session` 启动脚本、`share/vulkan/icd.d/asl_icd.aarch64.json`、`share/mobileglues/config.json`、许可证与 `SHA256SUMS`）；
- `opt/audio/`（随 `runtime/audio/android` 引入）：`runtime/audio/native/assets/mnt/opt/audio/` 下的 ALSA/PipeWire 只读配置模板；
- `run/{pulse,wayland,xdg}/`（由核心 `//runtime/core/sentry/assets:mnt` 通过 `bundle_tree.empty_dirs` 生成）：各目录仅含内容为 `{}` 的隐身 `.metadata`，经 `decorfs` 物化为 `0555` 只读纯空挂载点目录，避免各可选子系统资产重复声明，并保证 APK 与 standalone `go:embed` 拥有完全一致的挂载点拓扑。

最终 APK 对整个 `assets/mnt/` 子树逐文件使用 ZIP 的 `STORED`（不压缩）方法，包含无扩展名的 `boot`/`tini`、`.metadata` 和全部嵌套文件。APK 打包规则不忽略以 `.` 开头的资产文件，确保 `.metadata` 正常打包进 APK。

逻辑资源名直接相对于 `mnt/`，目录枚举和文件打开都以它为根。Android 通过 `AssetManager.list` 取得子项，普通文件长度取自 `AssetManager.openFd` 返回的 `AssetFileDescriptor`，`.metadata` 由 Go 侧直接通过 `golang.org/x/mobile/asset.Open`（NDK `AAssetManager_open`）读取（无需额外 Kotlin 桥接，也不走 Supervisor AppFuse 代理）。standalone 使用 `embed.FS`（`//go:embed all:mnt`）。两种打包格式通过文件隐式形成目录，只含空目录的输入不会生成可挂载节点，因此需要预建的纯空挂载点目录统一由 `bundle_tree.empty_dirs` 在构建期生成内容为 `{}` 的隐身 `.metadata`（不向源码树落盘静态点文件），既让 APK 与 `embed.FS` 保留目录项，又经 `decorfs` 对容器呈现为纯空 `0555` 目录。

APK assets 与 Go `embed.FS` 均不保留源文件 POSIX 权限位，也不原生支持符号链接。每个需要声明可执行文件、虚拟符号链接或纯空挂载点占位的目录在构建期自动生成 `.metadata`（UTF-8 JSON，支持 `executables` 数组与 `symlinks` 映射；空挂载点目录为 `{}`），由 `decorfs` 在装载只读资源树时读取并消费：

- `.metadata` 对 `decorfs` 外部完全隐身：不创建 VFS 目录项，`readdir`/`stat`/`lstat`/`open`/`readlink` 均不可见（返回 `ENOENT`）；
- 未出现在 `executables` 中的普通文件一律为 `0444`，不再通过读取文件头魔数猜测可执行权限；出现在 `executables` 中的普通文件为 `0555`；目录为 `0555`；
- `symlinks` 中的每一项直接创建为真实的 `S_IFLNK | 0777`（`DT_LNK`）虚拟符号链接，支持 `readlink` 与相对路径解析；
- 若 `.metadata` 包含未知字段、不存在的 `executables`、非法名字/空目标或与同名目录项冲突，挂载直接失败。

| 节点类型 | 判定规则 | 模式 |
|---|---|---|
| 目录 | 目录项 | `0555` |
| 可执行或共享库文件 | 所在目录 `.metadata` 的 `executables` 显式列出 | `0555` |
| 符号链接 | 所在目录 `.metadata` 的 `symlinks` 显式声明 | `0777`（`S_IFLNK`） |
| 其他普通文件 | 未列入 `executables` 的普通文件 | `0444` |

`opt/glibc/SHA256SUMS`、`opt/xta64/SHA256SUMS` 与 `opt/graphics/SHA256SUMS` 各覆盖本组件对 guest 可见的文件（不含隐藏 `.metadata`），是可读取的校验文件。

## Resources 接口

| 操作 | 契约 |
|---|---|
| `ReadDir(name)` | 枚举直接子项的名称、原始模式与长度。`.` 表示整个资源根。 |
| `ReadFile(name)` | 进程内返回小资源字节副本（如目录 `.metadata`），不分配可映射 FD 或 AppFuse 代理。 |
| `OpenFD(name)` | 交付可读、可共享映射的文件 FD；可映射由实现方保证。逻辑偏移从 0 开始，EOF 等于单个资源长度。调用方接管所有权。 |

产品构建用 `rosetta_mobile_assets` 明确选择 APK。Kotlin 入口把同一个宿主适配器作为进程回调和 APK 资源接口交给 Sentry。目录元数据在 Sentry 读取，资源 FD 通过本 Worker 的 `IWorkerHost.openAssetFd` 向 Supervisor 取得。Supervisor 重启认养后，后续请求使用新交付的 host。Android shell 下的 standalone 驱动只提供进程回调，资源与其他 Linux 测试一样来自同源 embed。普通消费者只依赖 Resources。

## FD 的取得与释放

```mermaid
sequenceDiagram
    participant S as Sentry / decorfs
    participant U as Supervisor
    participant K as Android 内核
    participant E as executor
    S->>U: 首次打开 inode，按相对路径请求 FD
    opt Supervisor 首次见到该文件
        U->>K: 用 AssetFileDescriptor 注册只读代理
        K-->>U: 原始 proxy FD
        U->>K: 以 PROT_READ、MAP_SHARED 映射一页并解除
        alt 映射成功
            Note over U: 保留代理 FD 到进程退出
        else AppFuse 不可用或拒绝映射
            U->>U: 从 asset 复制到 cache，打开后立即 unlink
            Note over U: 保留副本 FD，路径不再存在
        end
    end
    U-->>S: 通过 AIDL 返回 dup，接收端 detachFd
    S->>E: 捐出同一 inode 的 FD
    E->>K: 映射资源
    opt 页缓存未命中且是 AppFuse 代理
        K->>U: 共享 HandlerThread 执行 onRead
        U-->>K: 从 APK 对应偏移读取
    end
```

| 环境 | 首次打开一个文件时 | 后续读取和映射 |
|---|---|---|
| Android，AppFuse 允许只读共享映射 | Supervisor 按资源路径取得共享 proxy FD，并已用一页映射确认可用；AIDL 向 Sentry 交付副本，Sentry 使用 `detachFd()` 转给 Go | decorfs 内的 inode 复用这个 FD。AppFuse 在缺页或读取需要数据时向共享 HandlerThread 发请求 |
| Android，AppFuse 不可用或拒绝映射 | Supervisor 把该文件从 APK assets 复制到 `<cacheDir>/asset-fd/`，打开后立即 unlink，只交出这个匿名文件的 FD | 复用该 inode 的副本 FD；页缓存由 Linux 按内存压力回收 |
| standalone | 从 embed 文件流式生成匿名 memfd | 复用该 inode 的 memfd |

判定在 Supervisor 的进程里完成，每个文件一次。它与消费 FD 的 Sentry、executor 同 UID、同 SELinux 域（`:supervisor` 与 `:workerN` 都是普通应用进程），而 mmap 权限只取决于域、文件与挂载，所以这个结果对消费方成立。取得代理失败（`StorageManager` 不可用、桥接拒绝、代理打开失败）与代理不能共享映射这两类失败都走副本；`EACCES`、`EPERM`、`ENODEV`、`EOPNOTSUPP`、`ENOSYS` 之外的错误原样上报。Go 侧不再探测：`OpenFD` 只转发 Supervisor 交付的 FD，没有 APK 后端时生成 memfd；负 errno 作为错误上报，不做第二次尝试。

暂存区只在「打开与 unlink 之间进程被杀」时留下文件，这类副本没有任何 FD 持有。Supervisor 每次启动先删除整个 `<cacheDir>/asset-fd/`，再开始服务资源请求；系统清理 cache 目录也不会影响已 unlink 的 FD。副本与资源等大，只在回退路径上随 Supervisor 存活，AppFuse 可映射时为零。

memfd 的宿主打开模式由 Linux 固定为 `O_RDWR`。decorfs 只发布 guest 的只读文件和读/执行映射，私有可写映射由 gVisor 写时复制。

Supervisor 进程按规范的相对资源路径索引已打开的 FD。每个名字只有一个创建者，并发请求等待同一个结果并取得同一个 inode，不同名字的创建互不阻塞；创建失败不缓存，下一次请求重试。每个成功创建的原始 FD 一直由进程持有，容器关闭和 Service 重建均保留它。每个用过的文件占一个外层 FD 和一个内层 APK FD；回退路径上占副本文件的一个 FD，页缓存同样由 Linux 按内存压力回收。

AIDL 序列化返回值时会关闭发送方提供的 ParcelFileDescriptor。Supervisor 对缓存原件调用 `dup()` 作为返回值，Binder 为接收进程安装引用同一内核文件的 FD。各 Sentry 和 executor 的映射共享同一 inode 的页缓存，guest 的每次 open 独立维护文件偏移。[Android 的返回值所有权契约](https://developer.android.com/reference/android/os/ParcelFileDescriptor#writeToParcel(android.os.Parcel,int))

Supervisor 的资源代理使用进程唯一的 AppFuse 回调 HandlerThread。`onGetSize` 返回 asset 长度，`onRead` 从 APK FD 的 `startOffset + offset` 读取，并以该 asset 的末尾为界。最终释放代理时，`onRelease` 关闭内层描述符。Supervisor 进程退出同时结束这些代理的服务，原容器可能在后续读取或缺页时遇到 I/O 错误。新的 Supervisor 按请求建立新的代理。宿主工具下载走另一条路径（见下节），不经过 AppFuse。

## 运行资源挂载

| 访问位置 | 可见内容 |
|---|---|
| Sentry 源命名空间的 `<dataDir>/assets/` | 挂载点由 Sentry 在命名空间内创建，宿主没有对应目录；资源字节保存在 APK 中，普通 VFS 目录操作可枚举全部已打包子项，容器装配前即可访问 |
| 容器的 `/mnt/asl/` | 源命名空间 `<dataDir>/assets/` 的单次整树 1:1 只读挂载，同一文件在两处的设备号和 inode 号相同；包含静态载荷 `opt/{audio,glibc,graphics,init,xta64}/` 与预创建的只读纯空挂载点目录 `run/{pulse,wayland,xdg}/` |
| 容器的 `/mnt/asl/run/{pulse,wayland,xdg}` | 未启用音频或显示能力时为 `decorfs` 由隐身 `{}` `.metadata` 物化的 `0555` 只读纯空目录；启用对应能力时由 OCI 挂载直接覆盖为 `pulse/`（只读 bind）、`wayland/`（只读 bind）与 `xdg/`（容器用户可写 `tmpfs`，作 `XDG_RUNTIME_DIR`） |
| 只读 OCI `bind`（源在 `<dataDir>/assets/` 下） | 从源命名空间查找该文件或目录并只读挂入容器（如容器引擎 `--init` 将 `opt/init/tini` 挂入 `/sbin/docker-init`）；未带 `ro` 选项时启动报错 |

Sentry 的源命名空间随内核创建和释放。`<dataDir>/assets` 与 `<filesDir>` 的挂载点都在这个命名空间里创建；后者以宿主数据目录里的 `files/` 为内容来源（`files/` 不存在时 Sentry 先按 `0700` 建立），前者不需要宿主目录。容器启动时，Sentry 在执行 OCI 挂载之前先单次将 `<dataDir>/assets/` 只读 bind 到容器 `/mnt/asl/`，随后按原顺序执行全部 OCI 挂载（音频/显示挂载直接覆盖在预创建的 `/mnt/asl/run/{pulse,wayland,xdg}` 空目录挂载点上）；若同时挂载了 `/mnt/asl/run/wayland` 与 `/mnt/asl/run/xdg`，则自动在 `xdg/` 内建立 `wayland-0 -> ../wayland/wayland-0` 符号链接并持有 `wayland-0.lock` 的独占 BSD `flock`（使标准相对路径 `WAYLAND_DISPLAY=wayland-0` 可用且嵌套合成器自动顺延到 `wayland-1`）。同名或父路径挂载可以覆盖 `/mnt/asl` 或其子目录，只读 `/mnt/asl` 子树内的子挂载目标须已存在。没有可写层的 overlay rootfs 需要预先包含 `/mnt/asl` 目录。只读挂载复用源目录已有的 VFS 目录项和 inode。首次打开普通文件时，decorfs 才向 Resources 取得数据 FD。executor 通过现有映射通道接收该 FD。`/var/cache/x64loader` 由 rootfs 提供。[映射文件关联](../ipc/mapping-files.md)

checkpoint 一起保存源命名空间、容器挂载和资源名。恢复后两处路径继续引用同一 inode，已打开资源的数据 FD 从同一构建的 Resources 重新取得。

以下 standalone 用例在 userdebug 设备上检查任意子目录、首次打开时取得 FD、整根只读挂载、docker-init 的只读绑定，以及 loader 的解释器与运行库闭包。

```sh
bazel run //tools/device -- go -serial <设备序列号> -root -run 'Test(ArbitraryResourceDirectory|ResourceFD\w+|RuntimeResource\w+|ResourceBindMount|Box64InterpreterAndLoadSegments)$'
```

APK 的完整执行通过 [Box64 官方测试](../testing/x64-validation.md)验证。跨容器共享可通过对照不同 Sentry 与 Supervisor 所持资源 FD 的设备号和 inode 检查。

## Guest 音频客户端配置

App 选择 `:sys:audio` 后，Bazel 打包的 `assets/mnt/opt/audio/` 随 APK 合并，只读资源挂载将两份配置模板提供在 `/mnt/asl/opt/audio/`。镜像负责安装对应的客户端和插件，x86-64 使用 glibc 镜像。

全局只运行一个常驻 PulseAudio 服务进程（由 `:sys:audio` 通过 `@AutoService(RoleFactory::class)` 注册常驻顶层角色 `AudioRole`，Supervisor 在启动时拉起并保持存活）。宿主端点固定为 `<filesDir>/audio/pulse/native`（目录本身永久保留以维持既有容器 `decorfs` 挂载的同一 inode，重启只重建 `native` socket）。Android 装配方可使用 `AudioRole.socketDirectory(context)` 获得目录。

对于**本来就允许连接宿主 Unix socket** 的容器，调用方在 OCI spec 增加一个只读 bind，将该目录挂到 `/mnt/asl/run/pulse`，并为需要播放的进程提供 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native`（经 Docker Engine 启动时，声明标签/注解 `dev.rosetta.audio=true` 即可由引擎自动挂载 `/mnt/asl/run/pulse` 与可写 `tmpfs` `/mnt/asl/run/xdg`，并注入 `PULSE_SERVER` 与 `XDG_RUNTIME_DIR=/mnt/asl/run/xdg`）。使用独立环境的 exec 请求也由调用方给出地址。普通 runsc 的宿主 UDS 策略遵循原有设置；现有 `dev.gvisor.flag.host-uds` 作用于 rootfs 和普通 bind。多个挂载同一端点的容器由单一 PulseAudio 原生混音。

`AudioRole` 在独立 Worker 进程内按全局播放需求向 Android 申请唯一一份音频焦点：Rust 侧通过 `#[uniffi::export(async_runtime = "tokio")]` 将 `AudioServer` 的 `open()`、`nextActivity()`（`tokio::sync::watch`）、`setFocus()` 与 `shutdown()` 全部导出为原生 Kotlin `suspend fun`，Kotlin 侧 `AudioSession` 以单协程 Actor 汇聚播放需求与 `AudioManager` 回调，全部操作不占用主线程；Sentry 进程不加载 `librosetta_audio.so`。前台服务、容器暂停和 checkpoint 均沿用宿主既有行为。可在 guest 执行 `pactl info` 查看实际连接。

| Guest 应用 | 配置方法 | 播放验证 |
|---|---|---|
| ALSA | 安装发行版的 PulseAudio PCM/CTL 插件（Debian/Ubuntu 为 `libasound2-plugins`）。要让默认设备走 PulseAudio，在 `~/.asoundrc` 中单独加入一行 `</mnt/asl/opt/audio/alsa/pulse.conf>`。插件按 libpulse 的规则读取 `PULSE_SERVER`。 | `PULSE_SERVER=unix:/mnt/asl/run/pulse/native aplay -D default example.wav` |
| 原生 PipeWire | 安装并运行 Guest PipeWire、会话管理器及 `libpipewire-module-pulse-tunnel`。在 `${XDG_CONFIG_HOME:-$HOME/.config}/pipewire/pipewire.conf.d/` 创建指向 `/mnt/asl/opt/audio/pipewire/pulse-tunnel.conf` 的符号链接 `90-asl-audio.conf`，然后重启 Guest PipeWire。 | `pw-play --target asl_output example.wav` |

直接使用 libpulse 的应用只需可连接的服务器地址。ALSA 配置作用于 `default`，显式打开 `hw:` 的应用仍会查找内核声卡。PipeWire 配置把播放节点连接到该容器的 Unix socket，向 PulseAudio 请求 30 ms 延迟。[ALSA 插件配置](https://wiki.freedesktop.org/Software/PulseAudio/Documentation/User/PerfectSetup/) · [PipeWire Pulse Tunnel](https://pipewire.pages.freedesktop.org/pipewire/page_module_pulse_tunnel.html)

## Guest 显示接入

App 选择 `:sys:display` 后，Bazel 打包的 `assets/mnt/opt/graphics/` 随 APK 合并并挂载在 `/mnt/asl/opt/graphics/`。经 Docker Engine 启动容器并声明标签/注解 `dev.rosetta.display=true` 时（不支持共享网络的子容器，也不支持 checkpoint）：

- 引擎按 `SHA-256(containerId)` 前 16 位十六进制在宿主创建 `<filesDir>/d/<hex16>`（确保 `<dir>/s/wayland-0` 与 `<dir>/gpu` 远小于 Linux 108 字节 `sun_path` 上限），将 `<dir>/s/` 只读 bind 到 `/mnt/asl/run/wayland`，在 `/mnt/asl/run/xdg` 挂载容器用户可写 `tmpfs`（`mode=0700`），写入 `dev.rosetta.virtgpu.socket=<dir>/gpu` 注解启用 Sentry 虚拟 DRM 渲染节点 `/dev/dri/renderD128`（字符设备 `226:128` 与只读 `/sys/dev/char/226:128` 拓扑），并为初始进程及 `docker exec` 在未显式覆盖时注入 `WAYLAND_DISPLAY=wayland-0`、`XDG_RUNTIME_DIR=/mnt/asl/run/xdg`、`GFXSTREAM_TRANSPORT=virtio-gpu-pipe`、`GFXSTREAM_TESTDATA_PATH=/mnt/asl/opt/graphics/lib/private`、`MG_DIR_PATH=/mnt/asl/opt/graphics/share/mobileglues` 与 `LD_LIBRARY_PATH` 追加 `/mnt/asl/opt/graphics/lib`（若宿主 Kumquat 宣告硬件 Vulkan，再由 Sentry 注入 `VK_DRIVER_FILES=/mnt/asl/opt/graphics/share/vulkan/icd.d/asl_icd.aarch64.json`）。容器删除时由引擎移除 `<dir>`。
- `SentryRole` 在启动容器内核前通过 `RoleFactoryRegistry.find(RoleKey("display"))` 派生名为 `display:<containerId>` 的独立子 Worker（`DisplayRole`），由 `SentryChildBindings` 持有重要绑定并在容器退出时一并回收；`DisplayRole` 在 `<dir>/gpu` 暴露 Kumquat GPU 服务，并在 `<dir>/s/wayland-0` 直接暴露标准 Wayland Server。

## 宿主工具资产

`assets/host/` 是与 `mnt/` 平级的宿主工具树，只包含单一双架构（`x86_64` + `aarch64`）跨平台 Fat APE 可执行文件：

```text
assets/host/
└── devtools
```

`//devtools/cli:devtools` 经 Cosmopolitan Libc（`cosmocc`）、`@quickjs_ng` 与 `@nghttp2` 静态编译两份架构 ELF，通过 `apelink` 融合为单一 Fat APE 并经 `pecheck` 校验，由 `//app:rosetta_*` 直接打进 APK 的 `assets/host/devtools`。同一份二进制可在 macOS、Linux 与 Windows（x86_64 与 aarch64）运行；Windows 上下载后另存为 `devtools.exe`。

这棵树不进入 `assets/mnt/`、不进入 standalone 的 `go:embed`，也不会出现在 `/mnt/asl/`。宿主二进制保持 ZIP 的默认压缩（Deflate），代价是 `AssetManager.openFd` 不可用。

`DevToolsProvider` 的 `/host/devtools` 用 `AssetManager.open` 读出流，再写入一个新管道，把读端交给调用方：每次下载独立开流，没有缓存 FD、没有暂存目录，也不需要共享 inode 或 mmap。管道不适合 seek，`content read` 只顺序读到 EOF，因此没有影响；读取端提前关闭时写入端收到 `EPIPE` 并结束。`/attach/<port>/<token>` 的接入回执用同一个管道机制。

`/help` 面向直接用 adb 的人：它返回一段文本，说明 `/host/devtools` 与 `/attach/<port>/<token>` 各自做什么、怎么读取，以及调用者身份限制。文本是 `:devtools` 的字符串资源 `devtools_provider_help`（默认英文，`values-zh` 中文），随设备语言切换；只写 adb 命令与路径名，不重复 `devtools` 的命令清单——命令用法以取回后的 `devtools --help` 为准。

```sh
adb shell -T content read --uri content://com.github.rosetta.app.devtools/help
```
