# moby、platforms 与 sys 分支

[文档目录](../README.md) · [gVisor 分支](../gvisor/fork.md) · [术语表](../guide/glossary.md)

**`third_party/moby` 是 moby（Docker Engine）的分支，`third_party/platforms` 是 containerd/platforms 的分支，`third_party/sys` 是 moby/sys 的分支，工作分支都是 `rosetta`。补丁只放 Android 应用做不到的地方：没有 root、不能 chown、不能 mount、不能起 shim 进程。Linux 上的行为保持上游原样。**

App 进程的 seccomp 过滤器对 mount(2) 与 umount2(2) 直接终止进程，而不是返回错误，所以 Android 上任何代码路径都不能发出这两个系统调用；上游假定它们在无权限时返回 EPERM。

Go 的 `android` 目标同时满足 `linux` 构建约束，也匹配 `_linux.go` 文件。所以补丁把要替换的 Linux 实现加上 `!android`，Android 版本放在新的 `_android.go` 文件里，调用点不感知平台。

## 当前基线

| 子模块 | 上游基线 | 补丁 |
|---|---|---|
| `third_party/moby` | `docker-v29.10.0`（`06db173`）；containerd 2.4.2 经它的 go.mod 原样引入 | 26 个提交 |
| `third_party/platforms` | `v1.0.0-rc.5`（`94edf53`），即 moby 的 go.mod 要求的版本 | 1 个提交 |
| `third_party/sys` | `mount/v0.3.5`（`8d586cf`），即 moby 的 go.mod 要求的版本；`core/go.mod` 只替换其中的 `github.com/moby/sys/mount` 模块 | 1 个提交 |

## moby 补丁系列

按依赖顺序排列，每个提交只做一件事：

| 提交 | 内容 | 原因 |
|---|---|---|
| `daemon: use the app identity as root on android` | 新包 `daemon/internal/rootids` 的 `Pair` 代替 `IdentityMapping.RootPair`：Android 上没有 userns-remap 时返回 App 的 UID/GID，其余平台仍返回 `RootPair` | App 不能 chown 成 0:0，dockerd 创建的目录与文件只能属于 App；容器里的属主由 decorfs 的属性表表示 |
| `listeners: listen on app-owned and abstract sockets on android` | 文件 socket 属于 App、权限 0660，不改属组；`unix://@名字` 监听抽象 socket，按 SO_PEERCRED 只接受 App UID、root 与 shell UID。抽象 socket 部分由后面的 `listeners: stop listening on abstract sockets on android` 撤回，升级时两个提交合并 | App 不能 chgrp 到 docker 组 |
| `embedded: register android's containerd plugins` | Android 版 embedded-containerd 只注册上游 overlay snapshotter，不加载 runtime v2 的 shim 管理器，并提供监听地址与 TTRPC 服务、关闭 cgroup 指标；Linux、Windows 的插件导入移到各自文件 | Android 上不能 fork shim 进程；task 运行时与 differ 由进程内的调用方注册到 containerd 的全局插件表 |
| `daemon: keep plugin state under the exec-root on android` | 插件执行状态放在 exec-root 下的 `plugins/` | 上游固定为 `/run/docker/plugins`，App 只能写自己的数据目录 |
| `libnetwork: register the host and null drivers on android` | 只注册 host 与 null 驱动，不注册端口映射器；后面的 `libnetwork: let the embedder register network drivers on android` 在此之上加入调用方的驱动，升级时两个提交合并 | 上游 Linux 驱动依赖 netlink、iptables 与内核 bridge 设备 |
| `command: stop the daemon when the run context is cancelled` | `DaemonRunner.Run` 的 context 取消时走与 SIGINT/SIGTERM 相同的关闭路径 | 上游只响应信号；dockerd 在进程内运行时由调用方取消 context 来关闭 |
| `daemon: run containers from snapshot mounts on android` | 不在宿主 mount 容器的读写层：`snapshotter.Mounter` 返回可写层目录（overlay 的 upperdir 或 bind 的源目录），init 层直接写可写层目录；containerd 的容器记录带上 snapshotter 与 snapshot key，tasks 服务据此把 mount 列表交给运行时；不在宿主创建工作目录 | App 不能 mount。与 nerdctl 相同，mount 列表随 task 交给运行时，overlay 由运行时组装，工作目录由运行时创建 |
| `builder-next: use the stub executor on android` | BuildKit 用其他平台的占位执行器 | 上游执行器经 runc 运行构建步骤，找不到 runc 时 daemon 无法启动；没有 RUN 的构建可用，RUN 步骤报未实现 |
| `daemon: report linux as the container OS on android` | 新常量 `daemon/internal/platform.OS`：Android 上为 `linux`，其余平台为 `runtime.GOOS`；info、version、镜像平台匹配、拉取、导入、commit、构建与 stats 改用它 | 容器和镜像都是 Linux 的；`runtime.GOOS` 在 Android 上是 `android`，客户端与镜像索引都不认识 |
| `daemon: make no mount syscalls on android` | `daemon/internal/unix_noeintr` 的 Android 版 `Mount` 返回 EPERM、`Unmount` 返回 EINVAL；共享 IPC 的 tmpfs 与递归只读挂载的探测改经它调用 | 这两处直接调用 `unix.Mount`。共享 IPC（`--ipc shareable`）因此报 EPERM，只读 bind 挂载退回非递归只读，与内核不支持 mount_setattr 时相同 |
| `libnetwork/osl: keep sandboxes without network namespaces on android` | Android 版 `osl.Namespace` 不持有内核对象：记录 libnetwork 恢复的网卡、网关与路由，起始只有 Sentry 的 lo，`IPv6LoEnabled` 恒为真；默认 Namespace 代表 dockerd 自己的网络，`InvokeFunc` 就地执行。overlay 驱动不在 Android 上编译。后面的 `libnetwork/osl: configure the network namespaces of tasks through the embedder on android` 实现了这里原本返回 NotImplemented 的网卡与路由操作，升级时两个提交合并 | Linux 版用 bind mount 把网络命名空间固定到 sandbox 的 key，并经 netlink 进入命名空间配置；App 不能 mount，也不能创建或进入网络命名空间。容器的网络栈是 Sentry 的 netstack |
| `libcontainerd: create task bundles as the app identity on android` | 没有 user namespace 时，bundle 目录的属主取 `rootids.Pair`，Linux 上仍是 0:0 | 上游把新建的 bundle 目录 chown 成 0:0，App 做不到，任何 task 都创建失败 |
| `listeners: stop listening on abstract sockets on android` | 只保留 App 私有目录里的文件 socket | adb forward 不传递半关闭，Mac 经抽象 socket 收不到 attach 的输出；抽象 socket 改由 engine 的 [API 隧道](overview.md#docker-api)提供 |
| `libnetwork/ns: do not panic without netlink on android` | `ns.NlHandle` 返回每次请求单开 socket 的句柄，与 netlink 包级函数相同，请求以内核的错误失败 | App 不能打开 netlink socket，上游在第一次取句柄时 panic，例如地址池避开 on-link 路由时 |
| `daemon: read no bridge addresses from netlink on android` | `ifaceAddrs` 移到单独文件，Android 版不返回地址，缺省 bridge 网络从缺省地址池取子网 | bridge 设备在调用方的网络里，netlink 看不到；上游读 docker0 的地址失败会让 dockerd 启动失败 |
| `libnetwork: let the embedder register network drivers on android` | `libnetwork.SetDrivers` 设置的函数在 host 与 null 之后注册调用方的驱动，参数是 controller 的配置与 store | engine 在用户态实现 bridge 驱动，见[容器网络](overview.md#容器网络) |
| `libnetwork/osl: configure the network namespaces of tasks through the embedder on android` | `osl.SetNetwork` 设置的 `Network` 按 task 进程的 `/proc/<pid>/ns/net` 打开网络命名空间；Namespace 把网卡移入其中并按 Linux 的规则命名，为网关、缺省路由和静态路由加路由，网卡取子网包含下一跳的那张，与内核相同。sandbox 里的 bridge、在 sandbox 里创建的网卡与网卡 sysctl 仍返回 NotImplemented | 容器的网络栈在 Sentry 里，只有调用方能改 |
| `libnetwork: skip the DOCKER-USER chain on android` | Android 上用其他平台的空实现 | 这条链要用 iptables 程序创建，App 没有所需权限；Android 上网络的防火墙在调用方的网络里，没有用户链 |
| `sysinfo: report IPv4 forwarding as enabled on android` | `IPv4ForwardingDisabled` 恒为假 | 容器流量不经过内核的 IP 转发，由调用方在用户态路由；App 看到的 `net.ipv4.ip_forward` 为 0，上游会对每个 bridge 网络的容器警告网络不可用 |
| `libnetwork: run the embedded resolver through the embedder on android` | 所有 Namespace 的 `InvokeFunc` 都在 dockerd 自己的网络里执行，解析器的监听因此在 Android 上；调用方的 `NetworkNamespace` 增加 `Redirect`（把 task 发往某地址的流量转到 dockerd 网络里的地址）与 `Dial`（从 task 连出）。Android 版 `setupNAT` 把 `127.0.0.11:53` 转给监听，`dialExtDNS` 中从容器命名空间连接外部服务器的部分拆成 `dialInSandbox`，Android 上经 `Dial` | 上游在容器的网络命名空间里监听、用 DNAT 规则转发并连接外部服务器；task 的网络栈在 Sentry 里，dockerd 进不去，也没有可写的 iptables |
| `resolvconf: let the embedder name the daemon's resolv.conf on android` | `resolvconf.SetPath` 设置 `Path` 返回的文件；host 网络与自定义网络的容器原本直接读 `/etc/resolv.conf`，Android 上也读这个文件 | Android 没有 `/etc/resolv.conf`，容器只能拿到上游缺省的公共 DNS；dockerd 看到的网络属于调用方，与 rootless Docker 由 RootlessKit 提供它的命名空间里的 resolv.conf 相同 |
| `libnetwork: reach the host's nameservers through the embedder's network on android` | 调用方的 `Network` 增加 `Dial`；连接宿主 resolv.conf 里的服务器（`HostLoopback`）拆成 `dialInHost`，Android 上经它从调用方的网络连出 | 上游从 dockerd 进程的网络连接这些服务器；Android 上 dockerd 的网络属于调用方，resolv.conf 里的网关 DNS 只在调用方的网络里可达 |
| `libnetwork/osl: read interface statistics through the embedder on android` | 调用方的 `NetworkNamespace` 增加 `Statistics`，task 网卡的计数从它读取 | 上游经 netlink 在容器的网络命名空间里读网卡计数；网卡在调用方的网络栈里，`docker stats` 原本因网卡计数未实现而失败 |
| `daemon: list container processes from the runtime on android` | Android 版 `ContainerTop` 不执行 `ps`：运行时在 task 进程列表的 info 里给出每个进程的 `ps -ef` 各列（`google.protobuf.Struct`），dockerd 按列输出；其他 ps 参数报 InvalidParameter | 上游用 task 的 PID 在宿主执行 `ps`；容器的进程在运行时的内核里，宿主的 ps 看不到 |
| `daemon: sample the system CPU time without /proc/stat on android` | 打开 `/proc/stat` 的 `getSystemCPUUsage` 移到单独文件；Android 版返回开机时钟乘 `/sys/devices/system/cpu/online` 的 CPU 数 | App 读不到 `/proc/stat`，`docker stats` 每次采样都失败；`/proc/stat` 的合计包括空闲时间，同样随时间按在线 CPU 数增长，CPU 百分比只用两次采样之差 |
| `daemon: read the machine's memory on android` | 读取 `/proc/meminfo` 的条件加入 Android | Android 是 Linux 内核，有这个文件；上游只在 GOOS 为 linux 时读取，`docker stats` 没有内存限制时的上限因此变成 16 EiB |

## platforms 补丁

| 提交 | 内容 | 原因 |
|---|---|---|
| `Use linux as the default OS on android` | `DefaultSpec`、OS 规范化和只写架构时的 `Parse` 在 Android 上取 `linux` | moby 与 containerd 用默认平台选择镜像清单；上游取 `runtime.GOOS`，在 Android 上匹配不到任何 Linux 镜像 |

## sys 补丁

| 提交 | 内容 | 原因 |
|---|---|---|
| `mount: do not call mount(2) or umount2(2) on android` | Android 上 `Unmount` 与 `RecursiveUnmount` 返回 nil，与目标不是挂载点时相同；`Mount` 及 `MakePrivate` 等传播类型调用返回 EPERM，与无权限进程相同 | App 进程自己不可能有挂载。moby、BuildKit 与 go-archive 清理容器、删除目录和卷时都经这个包卸载，例如容器退出时的 `UnmountIpcMount` 与 `docker rm` 的 `EnsureRemoveAll` |

## 升级

1. 在 moby 子模块里以新的 `docker-v*` tag 为基新建分支，按上表顺序逐个 cherry-pick，解决冲突时保持每个提交的主题不变。
2. 以新 moby go.mod 要求的 `containerd/platforms` 与 `moby/sys/mount` 版本为基分别重放 platforms 与 sys 补丁。
3. 在子模块里分别以 `GOOS=linux` 和 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 运行 `go build ./daemon/... ./cmd/dockerd`。
4. 在引用这两个子模块的 Go 模块里运行 `go mod tidy`，跑 `./gradlew qualityCheck --warning-mode fail` 与设备验收。
5. 子模块指针与 go.mod 的变化放在同一个主仓提交里；旧分支在子模块里保留为 `backup/*`。

## 规则

- 新补丁先确认无法在树外实现：能由调用方注册插件、传配置或实现接口解决的，不改树内代码。
- 一个提交一个主题，提交说明用英文、遵循上游风格；不在补丁里顺带格式化或重构上游代码。
- Android 专属代码只进 `_android.go` 文件或 `android` 构建标签，Linux 上的行为与上游相同。
