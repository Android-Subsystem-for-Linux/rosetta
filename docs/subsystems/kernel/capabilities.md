# 容器内核装配

[文档目录](../../README.md) · [上游测试接入](../../testing/upstream-tests.md) · [运行期资产与 rootfs](assets-and-rootfs.md) · [术语表](../../guide/glossary.md)

**Sentry 使用上游 VFS、cgroupfs、netstack 和 host TTY 装配容器内核；本页说明根挂载、宿主 UDS 身份、虚拟 cgroup、虚拟网卡和真实 PTY 的接入方式。**

## 根挂载

```mermaid
flowchart TB
    NS["MountNamespace<br/>不可更换的底层根"] --> Anchor["只读、Locked 的空 tmpfs<br/>仅承载 namespace，不提供 guest 文件"]
    Anchor -->|"MountDisconnected + ConnectMountAt"| Root["正式根：decorfs<br/>计入 mounts，guest 看到这一层"]
    Root --> Host["原宿主 inode / 真实 I/O 错误"]
    Root --> Other["proc / sys / dev / 独立 tmpfs"]
    Root --> Loader["容器 /mnt/asl"]
    Src["Sentry 源命名空间<br/>&lt;dataDir&gt;/assets"] -->|整个资源根只读挂载| Loader
```

空 tmpfs 是 namespace 的固定底层根，被 decorfs 正式根覆盖；`MountNamespace.Root()` 返回顶层 decorfs。它没有 rootfs 上层数据、copy-up 或 COW，也不接收 assets 副本。引用由 MountNamespace/Kernel 持有并释放。

装配顺序复用固定[上游 runsc/boot/vfs.go](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/runsc/boot/vfs.go#L687)：创建 namespace，创建断开的 decorfs mount，连接到根。

PreparedMount 把固定宿主引用直接交给根 inode，没有独立文件进程或挂载 socketpair。原根 readonly、虚拟元数据和运行资源契约继续作用于实际 decorfs 根与独立挂载。root mount 通过正常连接计数，不修改 VFS 的私有计数器。

OCI 挂载在 `/dev` 的文件系统不论声明什么类型，都换成 gVisor 的设备文件系统 `dev`，与 runsc 相同：其中有 Sentry 注册的全部设备节点、`fd`/`stdin`/`stdout`/`stderr`/`ptmx` 链接与 `shm`、`pts` 目录，挂载选项不使用。Docker 在 `/dev` 挂的是 tmpfs，设备与链接由 runc 填入；Sentry 不执行 spec 的 `linux.devices`，所以这里必须是设备文件系统。

## 宿主 UDS 的身份

```mermaid
flowchart TB
    Guest["guest UID / GID"] --> DAC["通用 VFS 权限算法<br/>（decorfs 提供合成属性）"]
    DAC --> DecorFS["Sentry 内 decorfs<br/>transport.BoundSocketFD"]
    DecorFS --> Host["按真实 App 身份 connect / bind / accept<br/>原样保留真实宿主 errno"]
```

在[宿主文件系统](../storage/overview.md)中，guest DAC 仍在 Sentry 判断；decorfs 使用真实 App 身份直接执行宿主 socket 操作。guest UID/GID 用于虚拟属性，不传给真实宿主身份切换。HostUDS=all 使用宿主 endpoint；禁用或创建受限时使用 synthetic endpoint，listener 与已接受连接沿各自 FD 生命周期存活。

## 虚拟 cgroup v1

```mermaid
flowchart TB
    Kernel["Sentry Kernel"] --> Registry["上游 CgroupRegistry<br/>cpu · cpuacct · cpuset · devices · job · memory · pids"]
    Registry --> Roots["每个 controller 的内部 mount"]
    Roots --> Sub["本容器专属子 cgroup"]
    Sub --> View["/sys/fs/cgroup/&lt;controller&gt;<br/>经上游 VFS bind 暴露给容器"]
    Sub --> Tasks["Start / Exec 初始成员<br/>fork 子任务按上游规则继承"]
```

复用上游 `mountCgroupMounts`、`mountCgroupSubmounts` 的装配与引用所有权：登记 controller 的内部 filesystem/mount，在 Stage 创建容器子目录并挂到 guest，Start/Exec 使用该容器的初始成员身份。`proc` 输出、迁移和控制文件由上游实现。CPU/memory 默认值来自已有容器资源配置，不伪造宿主资源。

内核引导与 checkpoint 恢复时，Sentry 沿用上游 `runsc` 的做法：从宿主 `/proc/meminfo` 读取物理总内存并传给 `tmpfs.SetTotalHostMem`（决定未指定 `size=` 的 tmpfs 缺省 50% 上限），并将 `/proc/meminfo` 与 `sysinfo(2)` 汇报的总内存设为宿主机物理内存与 OCI `linux.resources.memory.limit` 的较小值。这只影响 guest 看到的总内存与 tmpfs 缺省上限，不对底层 `MemoryFile` 施加硬性分配配额。

OCI `type: cgroup`、`destination: /sys/fs/cgroup` 提供 v1 视图；现有 cgroup2 保留其原路径。全部状态属于本容器 Kernel，不访问或改写 Android 宿主 cgroup，不写 DB。

### cgroup 控制

`ISentry.readCgroupControl(controller, groupPath, name)` 与 `writeCgroupControl(controller, groupPath, name, value)` 复用 gVisor 的 cgroup 控制接口。运行和暂停状态均可调用。路径是虚拟 cgroup 层级内的绝对路径，文件名是组中的控制文件。v1 用控制器选择层级，例如 `cpu /<容器 ID> cpu.shares`。v2 用统一层级路径，例如 `memory / memory.current`。

`ISentry.updatePidsLimit(limit)` 将正整数写入 guest init 所在的 cgroup v2 子组的 `pids.max`，要求该子组已启用 pids 控制器。gVisor 在 guest fork 和 clone 时执行上限，现有任务保留。当前 `runsc update` 接受 `--pids-limit`。

## 虚拟网卡

| 输入 | 契约 |
|---|---|
| OCI annotation `dev.rosetta.network.extra-nics` | 非负整数；缺省为 0。大于 0 时要求 `dev.gvisor.flag.network=none` |
| 值为 N | 在初始 guest network namespace 创建 eth0…eth(N-1) |
| 需要额外网卡的测试 | 设置为 5，提供 eth0…eth4；sequence 最多同时需要 eth1…eth4 |

缺省的 `sandbox` 网络在初始网络命名空间创建经 NAT 网关出网的 eth0，地址、转发与发布端口见[容器网络](network.md)。本节的额外网卡只服务需要多张网卡的测试。

网卡由原 netstack 的 NIC/link endpoint API 在 Sentry 内创建，不使用 Android 真实网卡、宿主 TUN、root 或额外服务。额外接口不配置外部地址/路由；lo 的 IPv4/IPv6 地址、路由和正常收发保持原行为。绑定到额外接口的 socket 不应收到经 lo 到达的数据。

### 加入的网卡

运行时可以把网卡加入容器的初始网络命名空间，对应 runc 运行时把 veth 的一端移入新建的网络命名空间。[容器引擎](../engine/overview.md#容器网络)用它接入 Docker 的 bridge 网络。

| `ISentry` 方法 | 行为 |
|---|---|
| `addNetworkInterface(link, NetworkInterface)` | `link` 是已连接 `SOCK_DGRAM` socket 的一端，每个数据报是一个以太网帧，调用后归容器所有。Sentry 以 gVisor 的 fdbased 端点创建网卡，按消息设置名字、MAC、MTU 与地址，并为每个地址的子网加路由，与 Linux 添加地址时相同。名字已存在时返回 `EEXIST` |
| `removeNetworkInterface(name)` | 移除加入的网卡及经它的路由，关闭 `link`；不能移除 lo 或 annotation 创建的网卡 |
| `addRoute(Route)` / `removeRoute(Route)` | 经指定网卡的路由，网关可选；已有相同路由时返回 `EEXIST`，网卡不存在时返回 `ENODEV` |

容器启动前的变更由 Sentry 记下，内核创建后、init 运行前按调用顺序生效，因为 Sentry 的内核在 start 时才创建，而 dockerd 在 task 创建后、启动前配置网络。用数据报 socket 是因为对端关闭时它不会变为可读；`SOCK_SEQPACKET` 在对端关闭后一直读到 EOF，fdbased 会空转且不能停止。

初始网络命名空间的 `lo` 已启用。guest 创建的新网络命名空间只有一个尚未启用的 `lo`，应用通过 Netlink 设置 `IFF_UP` 时，由 netstack 配置 `127.0.0.1/8`、`::1/128` 和路由。回环网卡的 MTU 使用网络层字节数。恢复非初始网络命名空间时沿用上游策略，重建已启用、带默认地址的 `lo`。

### 连接与转发

宿主可以代容器的初始网络命名空间连出，也可以把 guest 发往某个地址的流量转给 Android 上的服务，分别对应在容器的网络命名空间里 connect 与设一条 DNAT 到宿主的规则。[容器引擎](../engine/overview.md#内嵌-dns)用这两项接入 libnetwork 的内嵌 DNS，`runsc port-forward` 用前者连接 guest 回环端口。

| `ISentry` 方法 | 行为 |
|---|---|
| `connect(network, address)` | Sentry 用 netstack 从初始网络命名空间连接 `address`，连上后交付 Unix socket 的一端：`tcp` 是流 socket，Unix socket 与 guest TCP 各方向的 EOF 独立传递，与网关的发布端口共用同一套双向复制；`udp` 是 `SOCK_SEQPACKET`，每条消息一个报文，调用方关闭 FD 时结束，发不出的报文像网络上一样丢失。TCP 连接被拒或 5 秒内未完成时返回错误；只接受运行或暂停中的容器 |
| `redirect(network, guestAddress, hostAddress)` | Sentry 在初始网络命名空间监听 `guestAddress`，每条 TCP 连接各自连接 Android 上的 `hostAddress` 后双向复制，Android 侧连不上时 guest 收到 RST；UDP 的每个 guest 来源对应一个 Android socket，应答以 `guestAddress` 为源发回，按 conntrack 的缺省时长老化（见[转发规则](network.md#转发规则)）。相同协议与 guest 地址的转发被替换；容器启动前的设置与加入的网卡一样在内核创建时生效 |

转发与连接的端点在 checkpoint 或内核关闭前回收。Android 上的服务看到的客户端是 Sentry 的 socket，同一设备上的其他 App 也能连接 Android 回环地址上的服务。

## 容器内的虚拟 PTY

Sentry 挂载 OCI 声明的 `devpts` 时，默认将主端设备 `pts/ptmx` 的权限设为 `0666`，普通 guest 用户可通过 `/dev/ptmx` 分配终端。调用方可用 `ptmxmode=` 指定其他权限。

## 真实 PTY FD

```mermaid
flowchart TB
    Fixture["App UID / 相同 SELinux 域的夹具<br/>创建 PTY 主、副端"] --> FD["保留主端<br/>副端作为 stdin PFD"]
    FD --> Binder["既有 ISentry.start(stdio)<br/>Binder 交付真实 FD"]
    Binder --> Import["host.IsTTY + host.NewFD(IsTTY)<br/>guest FD 0"]
    Import --> Test["TEST_HOST_PTY_FD=0<br/>原版 ELF 的 termios / winsize / SIGWINCH"]
```

PTY 经原 FD 导入路径进入 guest，不经过 CLI 文本流或 gRPC stdin 管道。双方的 dup/close、控制终端、窗口尺寸变化和前台进程组信号使用原上游机制。

`start/exec` 的 stdio 在每次远程 Binder 调用时复制。调用层（App / `EngineRole` / `DevToolsProvider`）在返回、失败或取消时关闭本层持有的 PFD；Sentry 将收到的副本通过 `detachFd` 交给 Go，由导入和任务退出路径关闭。每层只释放自己持有的 FD，输出 EOF 不依赖 Java GC。

保留原生 ioctl 的真实错误；不增加 SIGSYS 模拟，不修改 SELinux/seccomp，不以 EACCES/EPERM 自动触发 TTY 降级。对受宿主策略拒绝的 ioctl 保留原版子测试失败及宿主证据，不伪造成功。

## 多容器沙箱

OCI annotation `dev.rosetta.sandbox.multi-container=true` 为单个 Sentry 启用多容器沙箱模式，对标上游 `runsc` 的单沙箱多容器模型：

- 内核启动前对 `RootPIDNamespace` 调用 `ReserveInitTID()`，主容器与后续经 `CreateSubcontainer` 加入的子容器各自运行在独立的子 PID 命名空间内（也可在同沙箱内按目标容器 ID 共享 PID 或 IPC 命名空间）；`/proc` 与 `/dev/mqueue` 挂载绑定到对应容器的 PID/IPC 命名空间。
- 所有容器共享该 Sentry 的初始网络命名空间（回环 `127.0.0.1`、已加入网卡、路由与发布端口），同时各自持有独立的 `MountNamespace`、`UTSNamespace`、`IPCNamespace` 与 `/<容器 ID>` cgroup 子目录。
- 主容器退出不会向根 PID 命名空间内的兄弟容器发送 `SIGKILL`；只要沙箱内仍有未销毁的子容器，Sentry 保持内核运行，直到最后一个容器销毁或沙箱停止。未声明该 annotation 的单容器 Sentry 保持在根 PID 命名空间以 PID 1 运行，并拒绝创建子容器。

## 虚拟设备节点

Sentry 在挂载设备文件系统（`devtmpfs`）前按需注册以下内核扩展设备（位于 `runtime/core/sentry/pkg/sentry/extensions/`）：

| 节点 | 用途与开启条件 | 详细文档 |
|---|---|---|
| `/dev/shim` | A64 → x64 执行映像设备（始终注册） | [`/dev/shim` 执行接口](../execution/x64-compat.md#devshim-执行接口) |
| `/dev/ntsync` | Linux NT 同步原语设备（始终注册，供 Wine/Proton 等使用） | [NT 同步设备](ntsync.md) |
| `/dev/dri/renderD128` | VirtIO-GPU DRM 渲染节点（字符设备 `226:128` 及只读 `/sys/dev/char/226:128` 拓扑，按 `dev.rosetta.virtgpu.socket` 注解启用） | [显示与图形架构](../media/architecture.md) |
| `/dev/video0` | V4L2 M2M 硬件视频解码设备（字符设备 `81:0` 及 `/sys/class/video4linux/video0`，按 `dev.rosetta.video.socket` 注解启用） | [硬件视频解码](../media/video.md) |
