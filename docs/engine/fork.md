# moby、buildkit、platforms 与 sys 分支

[文档目录](../README.md) · [gVisor 分支](../gvisor/fork.md) · [术语表](../guide/glossary.md)

**`third_party/moby` 是 moby（Docker Engine）的分支，`third_party/buildkit` 是 moby/buildkit 的分支，`third_party/platforms` 是 containerd/platforms 的分支，`third_party/sys` 是 moby/sys 的分支，工作分支都是 `rosetta`。补丁只放 Android 应用做不到的地方：没有 root、不能 chown、不能 mount、不能起 shim 进程。Linux 上的行为保持上游原样。**

App 进程的 seccomp 过滤器对 mount(2) 与 umount2(2) 直接终止进程，而不是返回错误，所以 Android 上任何代码路径都不能发出这两个系统调用；上游假定它们在无权限时返回 EPERM。

Go 的 `android` 目标同时满足 `linux` 构建约束，也匹配 `_linux.go` 文件。所以补丁把要替换的 Linux 实现加上 `!android`，Android 版本放在新的 `_android.go` 文件里，调用点不感知平台。

## 当前基线

| 子模块 | 上游基线 | 补丁 |
|---|---|---|
| `third_party/moby` | `docker-v29.10.0`（`06db173`）；containerd 2.4.2 经它的 go.mod 原样引入 | 11 个提交 |
| `third_party/buildkit` | `v0.35.0`（`f55949d`），即 moby 的 go.mod 要求的版本 | 4 个提交 |
| `third_party/platforms` | `v1.0.0-rc.5`（`94edf53`），即 moby 的 go.mod 要求的版本 | 1 个提交 |
| `third_party/sys` | `mount/v0.3.5`（`8d586cf`），即 moby 的 go.mod 要求的版本；`core/go.mod` 只替换其中的 `github.com/moby/sys/mount` 模块 | 1 个提交 |
| `third_party/arcane` | `v3.1.1`（`eb6438a`），容器管理界面（Svelte 5 前端 + Go 后端） | 2 个提交（前端定制 + 后端启动加速） |

## moby 补丁系列

按依赖顺序排列，每个提交一个主题：

| 提交 | 内容 | 原因 |
|---|---|---|
| `daemon: run as the app identity on android` | 新包 `daemon/internal/rootids` 的 `Pair` 代替 `IdentityMapping.RootPair`：Android 上没有 userns-remap 时返回 App 的 UID/GID，其余平台仍返回 `RootPair`；dockerd 与 libcontainerd 为容器 root 建的目录、卷和 task bundle 都用它。插件执行状态放在 exec-root 下的 `plugins/` | App 不能 chown 成 0:0，也只能写自己的数据目录；容器里的属主由 decorfs 的属性表表示 |
| `listeners: listen on an app-owned socket on android` | 文件 socket 属于 App、权限 0660，指定 docker 以外的属组时报错 | App 不能 chgrp 到 docker 组；Mac 的访问由 engine 的 [API 隧道](overview.md#docker-api)提供 |
| `daemon: run tasks through the embedded containerd without mounting on android` | embedded-containerd 不注册平台插件，不加载 shim 管理器与 cgroup 指标，overlayfs snapshotter、task 运行时与 differ 由进程内的调用方注册；`snapshotter.Mounter` 返回可写层目录，init 层直接写入，容器记录带上 snapshot，tasks 服务把 mount 列表交给运行时，工作目录由运行时创建；`daemon/internal/unix_noeintr` 的 Android 版 `Mount` 返回 EPERM、`Unmount` 返回 EINVAL，共享 IPC 的 tmpfs 与递归只读探测经它调用；`info`/`version` 在 Android 上不执行宿主 `runc`/`docker-init --version`；`volume/local.SetRemoveAll` 允许调用方替换删除卷目录的实现；BuildKit 用占位执行器；`DaemonRunner.Run` 的 context 取消时按 SIGTERM 关闭 | App 不能 fork shim、不能 mount，Go 的 `os/exec` 在 Android 10 上触发被 seccomp 终止的 `pidfd_open(2)`，且运行时与 `docker-init` 不是宿主程序。与 nerdctl 相同，mount 列表随 task 交给运行时，overlay 由运行时组装。`--ipc shareable` 因此报 EPERM，只读 bind 挂载退回非递归只读，与内核不支持 mount_setattr 时相同；没有 RUN 的构建可用，RUN 步骤报未实现；dockerd 在进程内运行，只能由调用方取消 context 关闭 |
| `daemon: report linux as the container OS on android` | 新常量 `daemon/internal/platform.OS`：Android 上为 `linux`，其余平台为 `runtime.GOOS`；info、version、镜像平台匹配、拉取、导入、commit、构建与 stats 改用它 | 容器和镜像都是 Linux 的；`runtime.GOOS` 在 Android 上是 `android`，客户端与镜像索引都不认识 |
| `libnetwork: run container networks through the embedder on android` | 只内建 host 与 null 驱动，`libnetwork.SetDrivers` 注册调用方的驱动，overlay 驱动不编译；`osl.Namespace` 不持有内核对象，`osl.SetNetwork` 设置的 `Network` 按 task 进程打开网络命名空间，Namespace 把网卡移入、按 Linux 规则命名、加路由并经它读网卡计数，默认 Namespace 代表 dockerd 自己的网络；内嵌 DNS 在 dockerd 的网络里监听，`Redirect` 把 task 发往 `127.0.0.11:53` 的流量转过来，`Dial` 从 task 或调用方的网络连接外部与宿主的服务器；`resolvconf.SetPath` 指定 dockerd 的 resolv.conf；`ns.NlHandle` 不再 panic，缺省 bridge 从地址池取子网；跳过 DOCKER-USER 链，sysinfo 报告 IPv4 转发已开启 | App 没有 netlink、iptables 与网络命名空间；容器的网络栈是 Sentry 的 netstack，dockerd 的网络属于调用方，与 rootless Docker 的网络属于 RootlessKit 的命名空间相同。sandbox 里的 bridge、在 sandbox 里创建的网卡与网卡 sysctl 仍返回 NotImplemented，见[容器网络](overview.md#容器网络) |
| `daemon: read container processes and machine stats on android` | `ContainerTop` 不执行 `ps`，按运行时在 task 进程列表 info 里给出的 `ps -ef` 各列（`google.protobuf.Struct`）输出，其他 ps 参数报 InvalidParameter；系统 CPU 时间取开机时钟乘在线 CPU 数；读取 `/proc/meminfo` 的条件加入 Android | 容器的进程在运行时的内核里，宿主的 ps 看不到；App 读不到 `/proc/stat`，它的合计同样随时间按在线 CPU 数增长，CPU 百分比只用两次采样之差；上游只在 GOOS 为 linux 时读 meminfo，没有内存限制时上限变成 16 EiB |
| `sysinfo: report runtime cgroup capabilities on android` | `pkg/sysinfo` 的 Linux 实现加上 `!android`（共享 cpuset 解析），新的 `sysinfo_android.go` 直接报告运行时提供的 cgroup 能力（memory limit/reservation、cpu shares/cfs、cpuset、pids limit、cgroup namespaces）与网络转发 | App 读不到宿主的 cgroup 层次；容器的 cgroup 由 Sentry 内的 gVisor `cgroupfs` 提供，否则 `docker info` 报缺限额支持，且 `docker run`/`update` 拒绝资源参数 |
| `libcontainerd: reuse existing checkpoint content blob on android` | `writeContent` 在 Android 上遇到 `writer.Commit` 返回 `AlreadyExists` 时刷新 `containerd.io/gc.root` 标签并复用已有 blob | `docker checkpoint create` 在解包后只删掉临时镜像、blob 待异步 GC 回收；紧接着 `docker start --checkpoint` 重新归档出同一 SHA-256 时上游 `Commit` 会报 `already exists` |
| `daemon: access merged container filesystems through embedder on android` | `daemon/snapshotter.SetContainerFS` 注册宿主侧合并文件系统接口；Android 上 `withUser`/`execUser`、`containerExport`、`ImageService.Changes`、`checkVolumeDestination`/`populateVolume` 与 `archive_android.go`（`docker cp`）经该接口访问容器的叠加层与卷挂载，绕开宿主 `mount(2)` 与 `unshare(CLONE_NEWNS)` | App 不能在宿主挂载 overlayfs 或 `SwitchRoot`；只看可写层时镜像层里的 `/etc/passwd`、`/etc/group`、卷初始文件与未修改文件都不可见 |
| `buildkit: register android executor factory and attach bridge network via OnCreateRuntime` | `daemon/builder.SetBuildkitExecutorFactory` 注册 Android BuildKit 执行器工厂，替代 `executor_android.go` 占位实现；`network/bridge.go` 为非 Linux 命名空间按 task PID 经 `OnCreateRuntime` 附着 bridge 网卡 | Android 上 BuildKit `RUN` 经嵌入方 containerd 运行时启动 Sentry；执行器创建 task 拿到 Sentry PID 后通知 bridge 网卡加入该 Sentry 的 netstack |
| `libnetwork/nlwrap: return EACCES without calling netlink on android` | `nlwrap_linux.go` 加上 `!android`，`nlwrap_android.go` 所有方法直接返回 `syscall.EACCES` | Android SELinux 允许 `socket(AF_NETLINK)` 但拒绝 `bind(2)`；`vishvananda/netlink` 在 `bind` 前用 `os.NewFile` 包装了 FD，失败时直接 `unix.Close` 留下武装好的 GC finalizer，导致后续复用同一 FD 的 `history_c8d.db` 在 GC 时被意外关闭 |

## buildkit 补丁系列

| 提交 | 内容 | 原因 |
|---|---|---|
| `archutil: report registered platforms without chroot exec on android` | `util/archutil` 的 `check_android.go` 直接返回调用方经 `SetSupportedPlatforms` 注册的平台列表，不执行 `chroot` / `os/exec` 探测 | 上游在 `init()` 中尝试执行 `qemu-*` / `buildkit-qemu-*` 验证多架构支持，Android 无法 `chroot` 或运行宿主 QEMU，导致 `buildx inspect` 挂起或缺失 `linux/amd64` |
| `cache: use containerd differ instead of host overlay walk on android` | `cache/blobs_android.go` 经嵌入 containerd 的 `rosetta` differ 计算层 diff，替换依赖宿主 overlay mount + `filepath.Walk` 的路径 | 导出 `docker build` 生成的镜像层时避免在宿主执行 `mount(2)`，同时完整保留 decorfs 虚拟属主、xattr、硬链接与 whiteout |
| `android: access layered snapshots through embedder without host mounts` | 为 `solver/llbsolver/file`（`SetBackend`）、`cache/contenthash`（`SetChecksummer`）与 `cache/util`（`SetMountReader`）增加 Android 注册接缝；`cache/local` 经 `decorfs` 布局直接读取本地构建上下文 | `COPY`/`ADD`/`Mkdir`/`Mkfile`/`Symlink`/`Rm`、缓存内容哈希与前端读取 Dockerfile 均需穿透多层 snapshot 而不在宿主 `mount(2)` |
| `resources: disable /proc/stat and cgroup2 sampling on android` | `executor/resources/{sys,monitor}_linux.go` 加上 `!android`，Android 改用 `nolinux` 空采样实现 | 构建完成记录历史指标时上游读取 `/proc/stat` 与 cgroup2；Android SELinux 拒绝读取 `/proc/stat` 导致整个 build 在导出完成后报 `permission denied` |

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
