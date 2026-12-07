# moby、buildkit、platforms 与 sys 分支

[文档目录](../README.md) · [gVisor 分支](../gvisor/fork.md) · [术语表](../guide/glossary.md)

**`3rdparty/moby` 是 moby（Docker Engine）的分支，`3rdparty/buildkit` 是 moby/buildkit 的分支，`3rdparty/platforms` 是 containerd/platforms 的分支，`3rdparty/sys` 是 moby/sys 的分支，工作分支都是 `rosetta`。补丁只放 Android 应用做不到的地方：没有 root、不能 chown、不能 mount、不能起 shim 进程。Linux 上的行为保持上游原样。**

App 进程的 seccomp 过滤器对 mount(2) 与 umount2(2) 直接终止进程，而不是返回错误，所以 Android 上任何代码路径都不能发出这两个系统调用；上游假定它们在无权限时返回 EPERM。

Go 的 `android` 目标同时满足 `linux` 构建约束，也匹配 `_linux.go` 文件。所以补丁把要替换的 Linux 实现加上 `!android`，Android 版本放在新的 `_android.go` 文件里，调用点不感知平台。

## 当前基线

| 子模块 | 上游基线 | 补丁 |
|---|---|---|
| `3rdparty/moby` | `docker-v29.10.0`（`06db173`）；containerd 2.4.2 经它的 go.mod 原样引入 | 7 个提交 |
| `3rdparty/buildkit` | `v0.35.0`（`f55949d`），即 moby 的 go.mod 要求的版本 | 2 个提交 |
| `3rdparty/platforms` | `v1.0.0-rc.5`（`94edf53`），即 moby 的 go.mod 要求的版本 | 1 个提交 |
| `3rdparty/sys` | `mount/v0.3.5`（`8d586cf`），即 moby 的 go.mod 要求的版本；`runtime/core/sentry/go.mod` 只替换其中的 `github.com/moby/sys/mount` 模块 | 1 个提交 |
| `3rdparty/arcane` | `v3.1.1`（`eb6438a`），容器管理界面（Svelte 5 前端 + Go 后端） | 3 个提交（后端品牌与启动加速、前端 Rosetta 定制与 UI 视觉统一、离线构建与 API 29 WebView 兼容） |

## moby 补丁系列

按依赖顺序排列，每个提交一个主题：

| 提交 | 内容 | 原因 |
|---|---|---|
| `daemon: run as the app identity and listen on an app-owned socket on android` | 新包 `daemon/internal/rootids` 的 `Pair` 代替 `IdentityMapping.RootPair`：Android 上没有 userns-remap 时返回 App 的 UID/GID，其余平台仍返回 `RootPair`；dockerd 与 libcontainerd 为容器 root 建的目录、卷和 task bundle 都用它，插件执行状态放在 exec-root 下的 `plugins/`；文件 socket 属于 App、权限 0660，指定 docker 以外的属组时报错 | App 不能 chown 成 0:0、不能 chgrp 到 docker 组，也只能写自己的数据目录；容器里的属主由 decorfs 的属性表表示，Mac 的访问由 engine 的 [API 隧道](overview.md#docker-api)提供 |
| `daemon: report linux as the container OS on android` | 新常量 `daemon/internal/platform.OS`：Android 上为 `linux`，其余平台为 `runtime.GOOS`；info、version、镜像平台匹配、拉取、导入、commit、构建与 stats 改用它 | 容器和镜像都是 Linux 的；`runtime.GOOS` 在 Android 上是 `android`，客户端与镜像索引都不认识 |
| `daemon: embed containerd runtime, buildkit executor, and checkpoint support on android` | embedded-containerd 不注册平台插件、不加载 shim 管理器与 cgroup 指标，overlayfs snapshotter、task 运行时与 differ 由调用方注册；容器记录带上 snapshot，tasks 服务把 mount 列表交给运行时，`snapshotter.Mounter` 返回可写层目录，`volume/local.SetRemoveAll` 接管卷清理；`daemon/internal/unix_noeintr` 的 Android 版 `Mount`/`Unmount` 返回 EPERM/EINVAL，`info`/`version` 不执行宿主 `runc`/`docker-init`，`DaemonRunner.Run` 支持 context 取消关闭；`daemon/builder.SetBuildkitExecutorFactory` 注册 Android BuildKit 执行器并通过 `OnCreateRuntime` 按 task PID 附着 bridge 网卡、禁用 MergeOp/DiffOp；`libcontainerd` 的 `writeContent` 在遇到 `AlreadyExists` 时刷新 `containerd.io/gc.root` 标签复用已有 checkpoint blob | App 不能 fork shim、不能 mount，Go 的 `os/exec` 在 Android 10 上触发被 seccomp 终止的 `pidfd_open(2)`，且运行时与 `docker-init` 不是宿主程序；BuildKit `RUN` 经嵌入方 containerd 运行时启动 Sentry 并附着 netstack；`docker checkpoint create` 删掉临时镜像后异步 GC 尚未回收 blob，紧接着 `docker start --checkpoint` 会遇到 `already exists` |
| `daemon: access merged container filesystems through embedder on android` | `daemon/snapshotter.SetContainerFS` 注册宿主侧合并文件系统接口；Android 上 `withUser`/`execUser`、`containerExport`、`ImageService.Changes`、`checkVolumeDestination`/`populateVolume` 与 `archive_android.go`（`docker cp`）经该接口访问容器的叠加层与卷挂载，绕开宿主 `mount(2)` 与 `unshare(CLONE_NEWNS)` | App 不能在宿主挂载 overlayfs 或 `SwitchRoot`；只看可写层时镜像层里的 `/etc/passwd`、`/etc/group`、卷初始文件与未修改文件都不可见 |
| `libnetwork: run container networks through the embedder on android` | 只内建 host 与 null 驱动，`libnetwork.SetDrivers` 注册调用方驱动，overlay 驱动不编译；`osl.Namespace` 通过 `osl.SetNetwork` 接入 Sentry netstack（移入网卡、命名、路由、接口计数与 `127.0.0.11:53` 内嵌 DNS 转发/拨号）；`resolvconf.SetPath` 指定 dockerd 的 resolv.conf；跳过 DOCKER-USER 链并报告 IPv4 转发开启；`nlwrap_linux.go` 加上 `!android`，`nlwrap_android.go` 直接返回 `syscall.EACCES` 不触碰 netlink socket | App 没有 netlink、iptables 与网络命名空间，SELinux 允许 `socket(AF_NETLINK)` 但拒绝 `bind(2)`，上游 `vishvananda/netlink` 失败路径遗留武装好的 `*os.File` GC finalizer 会在 FD 复用后误关 `history_c8d.db`；容器网络栈由 Sentry netstack 提供，见[容器网络](overview.md#容器网络) |
| `daemon: report container processes, stats, and cgroup capabilities on android` | `ContainerTop` 不执行宿主 `ps`，按运行时在 task 进程列表 info 里提供的 `ps -ef` 各列输出；系统 CPU 时间取开机时钟乘在线 CPU 数，读 `/proc/meminfo` 条件加入 Android；`pkg/sysinfo` 的 Linux 实现加上 `!android`（共享 cpuset 解析），`sysinfo_android.go` 直接报告运行时提供的 cgroup 能力与网络转发 | 容器进程在运行时的内核里、宿主 `ps` 看不到；App 读不到 `/proc/stat` 与宿主 cgroup 层次，容器 cgroup 由 Sentry 内的 gVisor `cgroupfs` 提供 |
| `daemon: allow android embedders to forward container labels to OCI annotations` | 在 `daemon/oci_linux.go` 用 `withAnnotations(c)` 替换直接的 `coci.WithAnnotations`；Android 版提供通用钩子 `daemon.SetAnnotationLabelFilter(func(key string) bool)`，由调用方在树外选择需转发到 OCI spec annotations 的容器标签（显式 `HostConfig.Annotations` 优先），非 Android 保持上游行为不变 | Docker 容器创建 API 与管理界面暴露 `Config.Labels` 而非 `HostConfig.Annotations`；由调用方注册过滤规则避免在 moby 树内硬编码产品标签前缀 |

## buildkit 补丁系列

| 提交 | 内容 | 原因 |
|---|---|---|
| `android: access layered snapshots and export blobs through embedder without host mounts` | `cache/blobs_android.go` 经嵌入 containerd 的 `rosetta` differ 计算层 diff；为 `snapshot.LocalMounter`、`solver/llbsolver/file`（`SetBackend`）、`cache/contenthash`（`SetChecksummer`）、`cache/util` 与 `frontend/gateway`（`SetMountReader`）、`solver/llbsolver/mounts`（secret 临时目录）、`source/local`（UID/GID 映射为 App euid/egid）与 `cache/refs` 增加 Android 接缝，绕开宿主 `mount(2)` 与 `chown(2)` | App 不能执行宿主 `mount(2)` 与跨 UID `chown(2)`，且虚拟属主、xattr、opaque 标记与模拟硬链接保存在 decorfs 元数据中；文件操作、内容哈希、Dockerfile 读取与层导出均需经嵌入方访问多层 snapshot |
| `android: adapt archutil platform detection and resource sampling for Android` | `util/archutil` 的 `check_android.go` 返回调用方经 `SetSupportedPlatforms` 注册的平台列表，不执行 `chroot` / `os/exec` 探测；`executor/resources/{sys,monitor}_linux.go` 加上 `!android`，Android 改用 `nolinux` 空采样实现 | Android 无法 `chroot` 或运行宿主 QEMU，且 SELinux 拒绝读取 `/proc/stat` 与 `/sys/fs/cgroup` 导致构建导出完成后记录历史指标失败 |

## platforms 补丁

| 提交 | 内容 | 原因 |
|---|---|---|
| `Use linux as the default OS on android` | `DefaultSpec`、OS 规范化和只写架构时的 `Parse` 在 Android 上取 `linux` | moby 与 containerd 用默认平台选择镜像清单；上游取 `runtime.GOOS`，在 Android 上匹配不到任何 Linux 镜像 |

## sys 补丁

| 提交 | 内容 | 原因 |
|---|---|---|
| `mount: do not call mount(2) or umount2(2) on android` | Android 上 `Unmount` 与 `RecursiveUnmount` 返回 nil，与目标不是挂载点时相同；`Mount` 及 `MakePrivate` 等传播类型调用返回 EPERM，与无权限进程相同 | App 进程自己不可能有挂载。moby、BuildKit 与 go-archive 清理容器、删除目录和卷时都经这个包卸载，例如容器退出时的 `UnmountIpcMount` 与 `docker rm` 的 `EnsureRemoveAll` |

## arcane 补丁系列

| 提交 | 内容 | 原因 |
|---|---|---|
| `backend: brand as Rosetta, clear stale actor leases, and start faster` | Rosetta 图标与默认管理员显示名；启动前在确认 loopback UDP 端口未占用后清理本地 SQLite 中同地址的过期 Francis 宿主租约；HTTP 监听提前到调度器初始化之前；卷清理异步化、工作流根扫描合并为单次、跳过未变化或禁用任务的 actor 激活、只读 SQLite 连接去掉写 PRAGMA、存在本地用户时跳过无用的 Argon2id 占位哈希 | 进程被系统强杀（如 MIUI SwipeUpClean）后旧租约最长阻塞 150 秒；并发与串行启动开销使冷启动耗时过长 |
| `frontend: customize the web UI for Rosetta` | 界面品牌改为 Rosetta（Agent、Mobile、CLI 等真正属于 Arcane 的产品名保留）；只保留 en、zh-CN、zh-TW 三种语言并补译上游缺漏与机翻；统一与 Android Compose 1:1 对应的暖色 Light/Dark/OLED 表面、同心圆角阶梯（`6/8/10/12/16/20/26/32px`）、三键导航栏底部浮动净距（`max(24px, calc(var(--rosetta-inset-bottom) + 10px))`）及精准的 `html.no-blur` 毛玻璃槽位选择器；宽屏底部引擎状态栏与双栏分屏，手机端四列图标底部菜单、顶端引擎卡片及顶部向下拖动取消默认越界滚动（不依赖 `touch-action: pan-down`）；去除远程环境入口、手机端退出登录与内置版本号；新增 `/settings/rosetta` 统一保存 `daemon.json` 与镜像源探活、本地容器 Wayland 显示与音频开关/活跃窗口状态卡、首屏可交互桥接上报，并在宿主桥下跳过 Service Worker 注册 | 这是 App 专用的单机界面：登录由 App 自动完成，网页与原生 Compose 界面需保持统一视觉与转场衔接；裁剪 23 种语言使容器页首屏 JS 由 2.36 MB 降到 1.78 MB；避免全屏毛玻璃与手势越界滚动冲突，直接管理本机引擎与客体显示/音频 |
| `frontend: support offline builds and Android API 29 WebView (Chromium 74+)` | 将 `@inlang/plugin-message-format` 与 `@inlang/plugin-m-function-matcher` 纳入 `frontend/package.json` + `pnpm-lock.yaml`，`project.inlang/settings.json` 改指 `./node_modules/@inlang/...`；新增面向 Android 10+（Chromium 74+）的单束原生 ESM 兼容管线（`frontend/legacy-webview/` + Vite `build.target: 'chrome74'`，无 SystemJS/Babel 双产物），现代 WebView（Chromium 125+）零额外开销直跑，Chromium 111–124 仅加载 `compat-polyfills.js`，Chromium 74–110 加载降级后的 `*.legacy.css`（`< 84` 另加 `flex-gap.legacy.css`）与 `legacy-theme.js`；将结构性 `:has()` 改为 Svelte 上下文/状态跟踪，并在 Shiki 中按正则 `/v` 能力保护 | 断网沙箱与 RBE（`dockerNetwork: off`）禁止构建期访问 jsDelivr；App 的 `minSdk` 为 29（Chromium 74+ 原生支持 ESM、`BigInt`、`env()`、Variable Fonts 与 Grid `gap`），在保持现代 WebView 零额外开销的同时让旧版系统 WebView 稳定渲染且不崩溃 |

## 升级

1. 在 moby 子模块里以新的 `docker-v*` tag 为基新建分支，按上表顺序逐个 cherry-pick，解决冲突时保持每个提交的主题不变。
2. 以新 moby go.mod 要求的 `moby/buildkit`、`containerd/platforms` 与 `moby/sys/mount` 版本为基分别重放 buildkit、platforms 与 sys 补丁。
3. 在子模块里分别以 `GOOS=linux` 和 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 运行 `go build` 验证双平台编译。
4. 在引用这些子模块的 Go 模块里运行 `go mod tidy`，跑 `bazel test --build_tests_only //...`、`bazel build //app:rosetta_debug //app:rosetta_release` 与设备验收。
5. 子模块指针与 go.mod 的变化放在同一个主仓提交里；改写过的旧分支头在 fork 里保留为 `archive/*` tag，主仓历史引用的提交因此仍可取得。

## 规则

补丁、提交与分支改写的规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md#docker-engine-系列与-arcane)。
