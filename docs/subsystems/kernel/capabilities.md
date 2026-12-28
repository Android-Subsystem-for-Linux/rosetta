# 容器内核装配、设备与内存

[文档目录](../../README.md) · [容器网络](network.md) · [运行期资产与 rootfs](assets-and-rootfs.md) · [checkpoint](checkpoint.md) · [上游测试接入](../../testing/upstream-tests.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/go/pkg/sentry/extensions/`

**Sentry 使用上游 VFS、cgroupfs、netstack、host TTY 与 memfd 装配容器内核，并按需注册扩展字符设备。本页说明根挂载、宿主 UDS 身份、虚拟 cgroup、PTY、多容器沙箱、扩展设备（含 `/dev/ntsync`）以及内存文件与用量统计；网络栈、网卡接入与端口转发见[容器网络](network.md)。**

```mermaid
flowchart TB
    Spec["OCI Spec · Annotations · rootfs / assets"] --> Boot["boot.New / Runtime 装配"]
    Boot --> MNS["MountNamespace<br/>decorfs 根 · /mnt/asl · /dev · /proc · /sys"]
    Boot --> CG["虚拟 cgroup v1/v2<br/>/sys/fs/cgroup"]
    Boot --> Net["初始 NetworkNamespace<br/>lo · NAT 网关 / 加入网卡（见 network.md）"]
    Boot --> NS["多容器隔离<br/>独立子 PID / Mount / UTS / IPC NS"]
    Boot --> Mem["动态内存文件<br/>memfd_create + pgalloc MemoryFile"]
    Boot --> Dev["内核扩展虚拟设备与协议<br/>/dev/xta64 · /dev/ntsync · /dev/dri/* · /dev/input/event0..3<br/>/dev/video0..N · /dev/video32..33 · /dev/tpm* · /dev/bus/usb/* · AF_BLUETOOTH · ShmExporter"]
```

## 根挂载

```mermaid
flowchart TB
    NS["MountNamespace<br/>不可更换的底层根"] --> Anchor["只读、Locked 的空 tmpfs<br/>仅承载 namespace，不提供 guest 文件"]
    Anchor -->|"MountDisconnected + ConnectMountAt"| Root["正式根：decorfs<br/>计入 mounts，guest 看到这一层"]
    Root --> Host["原宿主 inode / 真实 I/O 错误"]
    Root --> DevFS["/dev：替换为 gVisor dev 设备文件系统"]
    Root --> Other["proc / sys / 独立 tmpfs / /mnt/asl（见 assets-and-rootfs.md）"]
```

空 tmpfs 是 namespace 的固定底层根，被 decorfs 正式根覆盖；`MountNamespace.Root()` 返回顶层 decorfs。它没有 rootfs 上层数据、copy-up 或 COW，也不接收 assets 副本。引用由 MountNamespace/Kernel 持有并释放。

装配顺序复用固定[上游 runsc/boot/vfs.go](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/runsc/boot/vfs.go#L687)：创建 namespace，创建断开的 decorfs mount，连接到根。

`PreparedMount` 把固定宿主引用直接交给根 inode，没有独立文件进程或挂载 socketpair。原根 readonly、虚拟元数据和运行资源契约继续作用于实际 decorfs 根与独立挂载。root mount 通过正常连接计数，不修改 VFS 的私有计数器。

OCI 挂载在 `/dev` 的文件系统不论声明何种类型，一律替换为 gVisor 设备文件系统 `dev`（忽略原挂载选项），其中包含 Sentry 注册的全部设备节点、`fd`/`stdin`/`stdout`/`stderr`/`ptmx` 链接以及 `shm`/`pts` 目录。Sentry 不执行 OCI spec 的 `linux.devices`，因此必须由 `dev` 统一提供设备节点；`/mnt/asl` 运行期资产骨架与 EROFS 懒挂载见[运行期资产与 rootfs](assets-and-rootfs.md)。

## 宿主 UDS 的身份

```mermaid
flowchart TB
    Guest["guest UID / GID"] --> DAC["通用 VFS 权限算法<br/>（decorfs 提供合成属性）"]
    DAC --> DecorFS["Sentry 内 decorfs<br/>transport.BoundSocketFD"]
    DecorFS --> Host["按真实 App 身份 connect / bind / accept<br/>原样保留真实宿主 errno"]
```

在[宿主文件系统](../decorfs/overview.md)中，guest DAC 仍在 Sentry 判断；decorfs 使用真实 App 身份直接执行宿主 socket 操作。guest UID/GID 用于虚拟属性，不传给真实宿主身份切换。`HostUDS=all` 使用宿主 endpoint；禁用或创建受限时使用 synthetic endpoint，listener 与已接受连接沿各自 FD 生命周期存活。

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

内核引导与 checkpoint 恢复时，Sentry 沿用上游 `runsc` 的做法：从宿主 `/proc/meminfo` 读取物理总内存，并将 `/proc/meminfo`、`sysinfo(2)` 及未指定 `size=` 的 tmpfs 缺省 50% 上限统一按宿主机物理内存与 OCI `linux.resources.memory.limit` 的较小值计算。这只影响 guest 看到的总内存与 tmpfs 缺省上限，不对底层 `MemoryFile` 施加硬性分配配额。

OCI `type: cgroup`、`destination: /sys/fs/cgroup` 提供 v1 视图；现有 cgroup2 保留其原路径。全部状态属于本容器 Kernel，不访问或改写 Android 宿主 cgroup，不写 DB。

### cgroup 控制

- **读写控制文件**：`SentryControl.readCgroupControl(controller, groupPath, name)` 与 `writeCgroupControl(controller, groupPath, name, value)` 复用 gVisor 的 cgroup 控制接口，运行和暂停状态均可调用。`groupPath` 为虚拟 cgroup 层级内的绝对路径，`name` 为组内控制文件名。
- **cgroup v1**：通过 `controller` 选择层级（例如 `cpu /<容器 ID> cpu.shares`）。未挂载 cgroup2 时，因上游 `cgroupInode.WriteControl` 拒绝 `pids.max`、`cpuset.cpus` 等文件，`writeCgroupControl` 直接经对应内部 controller mount 的 VFS 路径（`writeCgroupV1FileLocked`）写入。
- **cgroup v2**：使用统一层级路径（例如 `memory / memory.current`）。
- **`pids` 上限更新**：`SentryControl.updatePidsLimit(limit)` 将正整数写入 guest init 所在 cgroup v2 子组的 `pids.max`（要求该子组已启用 `pids` 控制器）。gVisor 在 guest `fork`/`clone` 时执行上限，现有任务保留；`runsc update` 支持 `--pids-limit`。

## 容器内的虚拟 PTY

Sentry 挂载 OCI 声明的 `devpts` 时，默认将主端设备 `pts/ptmx` 的权限设为 `0666`，普通 guest 用户可通过 `/dev/ptmx` 分配终端。调用方可用 `ptmxmode=` 指定其他权限。

## 真实 PTY FD

```mermaid
flowchart TB
    Fixture["App UID / 相同 SELinux 域的夹具<br/>创建 PTY 主、副端"] --> FD["保留主端<br/>副端作为 stdin PFD"]
    FD --> Binder["既有 SentryControl.start(stdio)<br/>Binder 交付真实 FD"]
    Binder --> Import["host.IsTTY + host.NewFD(IsTTY)<br/>guest FD 0"]
    Import --> Test["TEST_HOST_PTY_FD=0<br/>原版 ELF 的 termios / winsize / SIGWINCH"]
```

PTY 经既有宿主 FD 导入路径进入 guest，不经过 CLI 文本流或 gRPC stdin 管道。双方的 `dup`/`close`、控制终端、窗口尺寸变化与前台进程组信号沿用 gVisor host TTY 实现。

`start/exec` 的 stdio 在每次远程 Binder 调用时复制。调用层（App / `EngineService` / `DevToolsProvider`）在返回、失败或取消时关闭本层持有的 PFD；Sentry 将收到的副本通过 `detachFd` 交给 Go，由导入和任务退出路径关闭。每层只释放自己持有的 FD，输出 EOF 不依赖 Java GC。

保留原生 ioctl 的真实错误；不增加 SIGSYS 模拟，不修改 SELinux/seccomp，不以 EACCES/EPERM 自动触发 TTY 降级。对受宿主策略拒绝的 ioctl 保留原版子测试失败及宿主证据，不伪造成功。

## 多容器沙箱

OCI annotation `dev.asl.sandbox.multi-container=true` 为单个 Sentry 启用多容器沙箱模式，对标上游 `runsc` 的单沙箱多容器模型：

- 内核启动前对 `RootPIDNamespace` 调用 `ReserveInitTID()`，主容器与后续经 `CreateSubcontainer` 加入的子容器各自运行在独立的子 PID 命名空间内（也可在同沙箱内按目标容器 ID 共享 PID 或 IPC 命名空间）；`/proc` 与 `/dev/mqueue` 挂载绑定到对应容器的 PID/IPC 命名空间。
- 所有容器共享该 Sentry 的初始网络命名空间（回环 `127.0.0.1`、已加入网卡、路由与发布端口），同时各自持有独立的 `MountNamespace`、`UTSNamespace`、`IPCNamespace` 与 `/<容器 ID>` cgroup 子目录。
- 主容器退出不会向根 PID 命名空间内的兄弟容器发送 `SIGKILL`；只要沙箱内仍有未销毁的子容器，Sentry 保持内核运行，直到最后一个容器销毁或沙箱停止。未声明该 annotation 的单容器 Sentry 保持在根 PID 命名空间以 PID 1 运行，并拒绝创建子容器。

## 虚拟设备节点

Sentry 在挂载 `/dev` 设备文件系统前，按需注册 `runtime/sentry/go/pkg/sentry/extensions/` 下的内核扩展设备与协议族。公共层 `extensions/internal/hostdev/` 提供共享的 P2P D-Bus 拨号与错误/FD 辅助、`SeqpacketClient`、sysfs 目录构造器、`NETLINK_KOBJECT_UEVENT` 广播器、`AhbBroker` 与 `sync_file`/FD 导出。

| 节点 / 接口 | 用途与开启条件 | 详细文档 |
|---|---|---|
| `/dev/xta64` | 始终注册（`extensions/xta64/`）；A64 → x86/x64 执行映像设备，同时服务 Linux ELF（`xta64/boot`）与原生 ARM64 Wine PE DLL（`native_code_bitmap` + `doorbell`） | [`/dev/xta64` 执行接口](../execution/x64-compat.md#devxta64-执行接口) · [Wine 兼容层](../execution/wine-compat.md) |
| `/dev/ntsync` | 始终注册；Linux NT 同步原语设备，供 Wine/Proton 等程序使用 | [NT 同步设备](#nt-同步设备) |
| `/dev/dri/card0` 与 `/dev/dri/renderD128` | 按 `dev.asl.virtgpu.socket` 启用；VirtIO-GPU DRM 主/渲染节点（`226:0` / `226:128`），配 `/sys/devices/platform/virtio_gpu`、`/sys/class/drm/*` 与 `/sys/dev/char/*`，支持 KMS master、page-flip、EDID 与 uevent 热插拔 | [图形架构](../graphics/architecture.md) |
| `/dev/input/event0..3` | 随 `dev.asl.virtgpu.socket` 启用；4 节点 Linux `evdev` 虚拟输入设备（`13:64..67`：触摸屏、键盘、相对/绝对鼠标），连接 `<dir>/input` `SOCK_SEQPACKET` 并暴露 `/sys/class/input/*` | [原生桌面与输入法接入](../graphics/desktop.md) |
| `/dev/video0..N` | 按 `dev.asl.camera.socket` 启用，连接 `CameraService`；V4L2 Capture 虚拟摄像头（`81:0..N`：后摄 `video0`、前摄 `video1`、外接递增），暴露 `/sys/class/video4linux/video*` | [摄像头子系统](../media/camera.md) |
| `/dev/video32` 与 `/dev/video33` | 按 `dev.asl.codec.socket` 及宿主硬件能力启用，连接 `CodecService`；V4L2 M2M 硬件视频解码（`81:32`）与编码（`81:33`），暴露 `/sys/class/video4linux/video{32,33}` | [硬件视频编解码](../media/codec.md) |
| `/dev/tpm0` 与 `/dev/tpmrm0` | 按 `dev.asl.tpm.socket` 启用，连接 `TpmService`；虚拟 TPM 2.0 原始帧（`10:224`）与内核资源管理器（`<dyn>:65536`），暴露 `/sys/class/{tpm,tpmrm}/*` | [虚拟 TPM 2.0](../devices/tpm.md) |
| `/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH` | 按 `dev.asl.bluetooth.socket` 启用，经 P2P D-Bus `dev.asl.Bluetooth1` + `SCM_RIGHTS` 连接 `BluetoothService`；提供 `BTPROTO_{HCI,L2CAP,RFCOMM}`，未启用时 `socket(AF_BLUETOOTH)` 返回 `EAFNOSUPPORT` | [虚拟蓝牙](../devices/bluetooth.md) |
| `/dev/bus/usb/<BBB>/<DDD>` 与 `/sys/bus/usb/devices/*` | 按 `dev.asl.usb=true` 启用，在 `SentryService` 同进程内经 `gobind`（`USBHost` + `USBDeviceSnapshot`）直连 Android `UsbManager`；动态暴露 `189:*` 节点、只读虚拟 Root Hub、动态 sysfs、`/run/udev` 与热插拔 uevent，并在进程内直调真实内核 `usbdevfs` ioctl | [USB 原始设备直通](../devices/usb.md) |
| `ShmExporter`（`dev.asl.Shm1`，无 `/dev/*` 节点） | 按 `dev.asl.inference.socket` 启用（`boot/inference.go`）；经宿主侧 P2P D-Bus 将容器原生 `tmpfs` `/dev/shm` 文件晋升并导出为宿主 `memfd`，供 `InferenceService` 零拷贝推理 | [宿主加速推理](../inference/overview.md) |

启用任一需要 udev 数据库的设备（`virtgpu`/`vinput`、`v4l2` 摄像头/编解码、`vtpm` 或 `usb`）时，`boot/mounts.go` 均在 `spec.Mounts` 之后挂载只读 tmpfs `/run/udev`（防止 `--tmpfs /run` 遮盖），预填 `/run/udev/{control,data/c*,tags/*}` 供未修改 `libudev`/`libusb`/`libinput`/`tpm2-tss` 自动枚举设备节点（`usb` 热插拔时由内核扩展按新设备原子刷新）。

## NT 同步设备

**无需 Android 宿主内核模块，Sentry 内置提供标准 `/dev/ntsync` 字符设备（`runtime/sentry/go/pkg/sentry/extensions/ntsync`），供 Wine/Proton 等程序以原版 Linux ioctl 实现 Windows NT 信号量、递归互斥量和事件同步原语。** 测试与验证见[测试与复现](../../testing/ntsync-validation.md)。

### 接入与生命周期

```mermaid
flowchart TB
    Guest["guest open(/dev/ntsync) 与 ioctl"] --> VFS["gVisor VFS / FDTable"]
    VFS --> Instance["每次 open 创建独立 ntsync 实例"]
    Instance --> Objects["派生同步对象匿名 FD<br/>信号量 · 互斥量 · 事件"]
    Objects --> Wait["等待队列登记与原子状态获取"]
    Wait --> Task["gVisor Task 阻塞等待<br/>（绑定 guest 时钟 · 信号中断 · 取消）"]
```

`boot.registerFilesystems` 在挂载 `/dev` 设备文件系统前注册该设备，权限为 `0666`；主设备号由当前 VFS 动态分配，不依赖 Android 的设备号。

| 对象 | 生命周期与作用域 |
|---|---|
| 设备实例 | 每次 `open` 独立创建；`dup`、`fork` 和 `SCM_RIGHTS` 传递保留原实例 |
| 同步对象 | 创建 ioctl 返回带 `FD_CLOEXEC` 的可读写匿名 FD；对象持有实例引用 |
| 等待 | 为全部输入 FD 保持引用，其他线程关闭 FD 不会撤销已登记的等待 |
| 释放 | 最后一个 FD 或在途操作引用释放后回收；不写数据库或宿主文件 |

一次等待只能使用同一设备实例创建的对象。重新打开 `/dev/ntsync` 得到的新实例不能等待旧实例的对象，即使调用者属于同一进程。对象可以经 guest FD 传递机制在进程间共享。

### 同步语义

实现以 Linux 官方 `drivers/misc/ntsync.c`、UAPI 和原版 selftests 为依据；固定来源见[测试输入来源](../../testing/ntsync-validation.md#测试输入来源)。

| 接口 | 行为 |
|---|---|
| 信号量创建、释放、读取 | 32 位计数与上限；溢出返回 `EOVERFLOW` 且不改状态 |
| 互斥量创建、解锁、读取 | 调用者指定 owner 标识，同 owner 可递归获取；错误 owner 返回 `EPERM` |
| `MUTEX_KILL` | 显式标记 owner 死亡；不根据 guest 线程退出自动推断；后续获取完成但返回 `EOWNERDEAD` |
| 事件创建、set、reset、pulse、读取 | 自动重置事件一次唤醒一个等待；手动重置事件保持有信号状态；pulse 原子完成唤醒并恢复无信号状态 |
| `WAIT_ANY` | 最多 64 个普通对象，原子获取一个；允许重复对象，初始检查按索引顺序 |
| `WAIT_ALL` | 全部对象同时可获取时才一起获取；否则一个也不获取；包含 alert 在内的重复对象返回 `EINVAL` |
| alert | 可独立结束等待，输出索引等于普通对象数量；初始检查优先普通对象 |
| 超时 | guest MONOTONIC 或 REALTIME 的绝对纳秒期限；`UINT64_MAX` 无限等待；超时返回 `ETIMEDOUT` |
| 信号 | 通过 Task 阻塞机制保留 Linux 的中断与 `SA_RESTART` 语义；已完成的获取优先于并发信号或超时 |

未知 ioctl 返回 `ENOTTY`，非法等待标志、非零 pad、零 owner、非法对象或跨实例对象返回 `EINVAL`。输入复制失败不执行操作；已提交操作的输出复制失败返回 `EFAULT`，不回滚对象获取或状态修改。等待成功只写回 `index`，互斥量解锁只写回旧递归计数，遵循 Linux UAPI 的输入输出字段范围。

### 并发与边界

- **锁粒度与唤醒**：普通对象操作仅取对象锁；对象上存在 `WAIT_ALL` 时，相关操作进入实例级多对象协调锁，通过对象锁交接取得状态访问权，并以原子获胜标记确保单次等待只完成一次。唤醒方在锁内直接提交获取状态再通知 Task，避免 `pulse` 后的 `reset` 丢失已完成获取；guest 内存复制与 Task 睡眠均在锁外执行。
- **接口与时间边界**：扩展仅依赖 gVisor 公开的 VFS、匿名 FD、Task、时钟与用户内存接口，不修改 gVisor 子模块。超时使用当前 guest 时钟；因上游 gVisor 尚未支持 `CLONE_NEWTIME` 与 `/proc/self/ns/time`，官方时间命名空间测试子项按原规则跳过。
- **状态保存**：设备实例与同步对象均标注 `// +stateify savable`，随 Sentry [checkpoint 与 restore](checkpoint.md) 一并保存和恢复，不写独立数据库或宿主文件。

## 内存文件与用量

**动态内存文件直接创建普通 `memfd`，创建失败直接返回真实错误；没有普通文件降级、`ASharedMemory_create` 或磁盘后端。**

```mermaid
flowchart TB
    S["sentry"] --> MF["memfd_create / CLOEXEC<br/>原 pgalloc MemoryFile"]
    MF --> Shared["asl 共享协议区"]
    MF --> Guest["guest / 独立 tmpfs 页面"]
    Shared --> E["Employee / executor"]
    Guest --> E
    E --> JIT["JIT arena<br/>memfd / 原 W^X 发布"]
```

| 对象 | 创建 / 传递 | 生命周期 |
|---|---|---|
| asl 共享协议区 | 在共享 `pgalloc.MemoryFile`（`"asl-memory"`，普通可增长 memfd，不加 seal）中为每个 `AddressSpace` 以 `Align: ProtocolAlign`（16 KiB）分配 `ProtocolBytes`（`0x814000`），连同 `ProtocolFileOffset` 经 `IExecutor.attach` 一次交付 executor | 引用归零并完成[空闲 executor 复用池](../process/lifecycle.md#空闲-executor-复用池)中的原 executor 死亡确认后归还区间 |
| guest/tmpfs `MemoryFile` | 普通 memfd，原 pgalloc（配 `DelayedEvictionManual` 与面向 EROFS / `F_SEAL_WRITE\|F_SEAL_SHRINK` memfd 的 48 MiB LRU 共享不可变相位重对齐缓存）；通过[映射文件协议与闲置缓存](../ipc/executor-channel.md#映射文件协议与闲置缓存)按需批量交付，稳定映射复用 | 扩容、16 KiB 宿主页 `subreleased16k` 归并打洞、清零与复用沿 pgalloc 机制，不启用 `DiskBackedFile`；checkpoint 保存前经 `StartEvictions` 排空相位重对齐缓存 |
| sentry 内部 `MemoryFile` | 普通 memfd | 原本地生命周期 |
| JIT code arena | executor 自有普通 memfd / 原 W^X 管理 | 翻译代码发布与执行引用由原机制管理 |
| [共享内存字节通道](../ipc/binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) | Sentry 创建固定大小的 memfd，随流的控制 FD 一次交付 Android 消费方 | 一次输出一个环，结束或取消后随 FD 和映射释放 |
| DBT 持久缓存 | 普通文件，`code_cache/shim/<group>/` 下按代追加的数据与索引，由 executor 的 Rust 缓存线程读写，见[持久缓存的文件](../execution/cache-and-coherence.md#持久缓存的文件) | 不是 memfd：进程内只留键表，包内容留在页缓存由各 executor 共享；命中后在本进程 Arena 发布再执行 |
| decorfs / stdio | 真实普通文件 / 流 FD | 保留真实文件语义，不视为内存降级 |

动态内存文件通过 `memfd_create` 创建、`ftruncate` 扩缩并经 `MAP_SHARED` 跨进程共享；各方解除映射并关闭所持 FD 后由内核立即回收。仅重启界面或 Supervisor 不保证释放存活 Employee 的引用，动态内存也没有宿主临时目录或残留扫描。静态资源的只读 FD 及其回收遵循[运行期资产与 rootfs](assets-and-rootfs.md)，Android 的 `statx`/`membarrier`/I/O 兼容见 [hostcompat](hostcompat.md)。

### 容器内存用量

CLI 和 UI 都通过容器 Sentry 的 `SentryControl.memoryUsage(full)`（解码为 `MemoryUsage`）查询内存。Sentry 为运行或暂停中的容器调用 gVisor 的 `control.Usage.Collect`，`MemoryUsage.total` 是总用量的字节数。容器尚未启动或已经退出时，查询返回错误。

默认查询读取 `MemoryFile` 已分配的字节数 `Unknown` 和 gVisor 记账的 `Mapped`。详细查询按 gVisor 类别拆分内存，沿用上游扫描限频。这个口径涵盖 gVisor 记账的内存，Android 进程 RSS 和 executor 的 JIT 容量另有各自的口径。
