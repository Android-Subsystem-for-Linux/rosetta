# 容器内核装配

[文档目录](../README.md) · [总 review](../architecture/overview.md#api36-能力与测试接入-review) · [上游测试接入](../development/upstream-tests.md)

**Sentry 使用上游 VFS、cgroupfs、netstack 和 host TTY；Worker、普通应用 UID、systrap/LISAFS 与资源来源保持既定契约。**

## 根挂载

```mermaid
flowchart TB
    NS["MountNamespace<br/>不可更换的底层根"] --> Anchor["只读、Locked 的空 tmpfs<br/>仅承载 namespace，不提供 guest 文件"]
    Anchor -->|"MountDisconnected + ConnectMountAt"| Root["正式根：Gofer<br/>计入 mounts，guest 看到这一层"]
    Root --> Host["原宿主 inode / 真实 I/O 错误"]
    Root --> Other["proc / sys / dev / 独立 tmpfs"]
    Other --> Loader["/sys/kernel/x64loader<br/>assets API → 内存 → 只读 guest tmpfs"]
```

空 tmpfs 是 namespace 的固定底层根，被 Gofer 正式根覆盖；`MountNamespace.Root()` 返回顶层 Gofer。它没有 rootfs 上层数据、copy-up 或 COW，也不接收 assets 副本。引用由 MountNamespace/Kernel 持有并释放。

装配顺序复用固定[上游 runsc/boot/vfs.go](https://github.com/google/gvisor/blob/26f3455a4cb9a377354c33aeac049080a077c79c/runsc/boot/vfs.go#L687)：创建 namespace，创建断开的 Gofer mount，连接到根。原根 readonly、虚拟元数据和运行资源契约继续作用于实际 Gofer 根与独立挂载。root mount 通过正常连接计数，不修改 VFS 的私有计数器。

## 宿主 UDS 的身份

```mermaid
flowchart LR
    Guest["guest UID/GID"] --> DAC["原 VFS 权限算法<br/>Sentry 虚拟元数据快照"]
    DAC --> Project["扩展存在：既有 HostOwner()<br/>得到真实 App UID/GID"]
    Project --> LISA["原 LISAFS ConnectWithCreds<br/>消息与字段布局不变"]
    LISA --> Gofer["Gofer 按真实 App 身份 connect<br/>保留真实宿主 errno"]
```

`dentry.connect` 与创建文件、bind socket 等路径使用同一身份规则：扩展存在时，发送既有 `GuestMetadataProvider.HostOwner()`；扩展缺席时保留上游凭据。guest DAC 在 Sentry 判断，Gofer 不切换成虚拟 guest UID/GID，不访问元数据 DB。既有创建/删除/hardlink 生命周期不变。

## 虚拟 cgroup v1

```mermaid
flowchart LR
    Kernel["Sentry Kernel"] --> Registry["原 CgroupRegistry<br/>cpu / cpuacct / cpuset<br/>devices / job / memory / pids"]
    Registry --> Roots["每个 controller 的内部 mount"]
    Roots --> Sub["本容器子 cgroup"]
    Sub --> View["/sys/fs/cgroup/<controller><br/>通过原 VFS bind 接入"]
    Sub --> Tasks["Start / Exec 初始成员<br/>fork 按上游继承"]
```

复用上游 `mountCgroupMounts`、`mountCgroupSubmounts` 的装配与引用所有权：登记 controller 的内部 filesystem/mount，在 Stage 创建容器子目录并挂到 guest，Start/Exec 使用该容器的初始成员身份。`proc` 输出、迁移和控制文件由上游实现。CPU/memory 默认值来自已有容器资源配置，不伪造宿主资源。

OCI `type: cgroup`、`destination: /sys/fs/cgroup` 提供 v1 视图；现有 cgroup2 保留其原路径。全部状态属于本容器 Kernel，不访问或改写 Android 宿主 cgroup，不写 DB。

## 虚拟网卡

| 输入 | 契约 |
|---|---|
| OCI annotation `dev.rosetta.network.extra-nics` | 非负整数；缺省为 0 |
| 值为 N | 在初始 guest network namespace 创建 eth0…eth(N-1) |
| 本轮需要额外网卡的测试 | 设置为 5，提供 eth0…eth4；sequence 最多同时需要 eth1…eth4 |

网卡由原 netstack 的 NIC/link endpoint API 在 Sentry 内创建，不使用 Android 真实网卡、宿主 TUN、root 或额外服务。额外接口不配置外部地址/路由；lo 的 IPv4/IPv6 地址、路由和正常收发保持原行为。绑定到额外接口的 socket 不应收到经 lo 到达的数据。

新建 guest network namespace 仍按 Linux 语义从 lo 开始，不自动复制初始 namespace 的额外网卡。产品代码只读取网络配置，不识别测试 ELF 名称。

## 真实 PTY FD

```mermaid
flowchart LR
    Fixture["App UID / 相同 SELinux 域的夹具<br/>创建 PTY 主、副端"] --> FD["保留主端<br/>副端作为 stdin PFD"]
    FD --> Binder["既有 IContainer.start(stdio)<br/>Binder 交付真实 FD"]
    Binder --> Import["host.IsTTY + host.NewFD(IsTTY)<br/>guest FD 0"]
    Import --> Test["TEST_HOST_PTY_FD=0<br/>原版 ELF 的 termios / winsize / SIGWINCH"]
```

PTY 经原 FD 导入路径进入 guest，不经过 CLI 文本流或 gRPC stdin 管道。双方的 dup/close、控制终端、窗口尺寸变化和前台进程组信号使用原上游机制。

`start/exec` 的 stdio 在每次远程 Binder 调用时复制。Supervisor 在转发返回、失败或取消时关闭本层收到的 PFD；Sentry 将自己的副本通过 `detachFd` 交给 Go，由导入和任务退出路径关闭。调用者负责自己的副本。每层只释放自己持有的 FD，输出 EOF 不依赖 Java GC。Supervisor 本地调用同样交出 stdio 端所有权，relay 继续使用管道的另一端。

保留原生 ioctl 的真实错误；不增加 SIGSYS 模拟，不修改 SELinux/seccomp，不以 EACCES/EPERM 自动触发 TTY 降级。对受宿主策略拒绝的 ioctl 保留原版子测试失败及宿主证据，不伪造成功。

## 实施边界

| 文件 / 模块 | 必要接入 |
|---|---|
| core/pkg/sentry/boot/rootfs.go | 复用上游空 namespace 根与 Gofer 正式根连接方式 |
| core/pkg/sentry/boot/filesystems.go、mounts.go、container.go、kernel.go | cgroup v1 内部登记、guest 挂载、Stage/Start/Exec 成员关系与现有资源配置 |
| core/pkg/sentry/boot/network.go、kernel.go | 额外虚拟网卡配置、初始 namespace 与新建 namespace 的区别 |
| core/pkg/roles/sentry/server_android_arm64.go、pkg/sentry/platform/systrap/stubhost_arm64.go | 允许既有自适应快速路径，hosted DBT使用200µs有界等待；[调度契约](../dbt/systrap.md) |
| third_party/gvisor/pkg/sentry/fsimpl/gofer/inode_impl.go | connect 复用已有可选 HostOwner 钩子；nil 原逻辑 |
| workers/.../SupervisorCoordinator.kt | start/exec 转发结束后归还本层 stdio FD 副本，所有版本共用 |
| 对应现有 Go / Android 定点测试 | 根计数、controller/成员、虚拟 NIC 和真实 PTY FD |

gVisor 接入独立提交，LISAFS/systrap 的协议 diff 必须为空。没有新的角色、组件池、Binder 注册接口、DB 表、内存后端或资源存储路径。
