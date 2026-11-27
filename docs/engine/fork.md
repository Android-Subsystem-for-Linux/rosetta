# moby、buildkit、platforms 与 sys 分支

[文档目录](../README.md) · [gVisor 分支](../gvisor/fork.md) · [术语表](../guide/glossary.md)

**`third_party/moby` 是 moby（Docker Engine）的分支，`third_party/buildkit` 是 moby/buildkit 的分支，`third_party/platforms` 是 containerd/platforms 的分支，`third_party/sys` 是 moby/sys 的分支，工作分支都是 `rosetta`。补丁只放 Android 应用做不到的地方：没有 root、不能 chown、不能 mount、不能起 shim 进程。Linux 上的行为保持上游原样。**

App 进程的 seccomp 过滤器对 mount(2) 与 umount2(2) 直接终止进程，而不是返回错误，所以 Android 上任何代码路径都不能发出这两个系统调用；上游假定它们在无权限时返回 EPERM。

Go 的 `android` 目标同时满足 `linux` 构建约束，也匹配 `_linux.go` 文件。所以补丁把要替换的 Linux 实现加上 `!android`，Android 版本放在新的 `_android.go` 文件里，调用点不感知平台。

## 当前基线

| 子模块 | 上游基线 | 补丁 |
|---|---|---|
| `third_party/moby` | `docker-v29.10.0`（`06db173`）；containerd 2.4.2 经它的 go.mod 原样引入 | 6 个提交 |
| `third_party/buildkit` | `v0.35.0`（`f55949d`），即 moby 的 go.mod 要求的版本 | 2 个提交 |
| `third_party/platforms` | `v1.0.0-rc.5`（`94edf53`），即 moby 的 go.mod 要求的版本 | 1 个提交 |
| `third_party/sys` | `mount/v0.3.5`（`8d586cf`），即 moby 的 go.mod 要求的版本；`core/go.mod` 只替换其中的 `github.com/moby/sys/mount` 模块 | 1 个提交 |
| `third_party/arcane` | `v3.1.1`（`eb6438a`），容器管理界面（Svelte 5 前端 + Go 后端） | 2 个提交（前端定制 + 后端启动加速） |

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
| `frontend: add Rosetta mascot theme, responsive layout, and settings page` | 为前端接入 Rosetta 吉祥物主题、移动端响应式布局与嵌入式设置页 | 适配 Android WebView 竖屏展示与 App 内嵌容器管理入口 |
| `frontend: report the first interactive page to the Android host` | 容器列表、登录提示或首屏错误在挂载后通过本机网页桥报告一次 | 让 Android 在网页可操作、首帧可绘制时执行[启动转场](../development/splash-screen.md) |
| `backend: clear stale local SQLite actor leases and accelerate startup` | 启动前在确认 loopback UDP 端口未占用后清理本地 SQLite 中同地址的过期 Francis 宿主租约；HTTP 监听提前到调度器初始化之前；卷清理异步化、工作流根扫描合并为单次、跳过未变化或禁用任务的 actor 激活、只读 SQLite 连接去掉写 PRAGMA、存在本地用户时跳过无用的 Argon2id 占位哈希 | 进程被系统强杀（如 MIUI SwipeUpClean）后旧租约最长阻塞 150 秒；并发与串行启动开销使冷启动耗时过长 |

## 升级

1. 在 moby 子模块里以新的 `docker-v*` tag 为基新建分支，按上表顺序逐个 cherry-pick，解决冲突时保持每个提交的主题不变。
2. 以新 moby go.mod 要求的 `moby/buildkit`、`containerd/platforms` 与 `moby/sys/mount` 版本为基分别重放 buildkit、platforms 与 sys 补丁。
3. 在子模块里分别以 `GOOS=linux` 和 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 运行 `go build` 验证双平台编译。
4. 在引用这些子模块的 Go 模块里运行 `go mod tidy`，跑 `./gradlew qualityCheck --warning-mode fail` 与设备验收。
5. 子模块指针与 go.mod 的变化放在同一个主仓提交里；改写过的旧分支头在 fork 里保留为 `archive/*` tag，主仓历史引用的提交因此仍可取得。

## 规则

- 新补丁先确认无法在树外实现：能由调用方注册插件、传配置或实现接口解决的，不改树内代码。
- 一个提交一个主题，提交说明用英文、遵循上游风格；不在补丁里顺带格式化或重构上游代码。
- Android 专属代码只进 `_android.go` 文件或 `android` 构建标签，Linux 上的行为与上游相同。
