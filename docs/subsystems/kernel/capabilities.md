# 容器内核装配、设备与内存

[文档目录](../../README.md) · [容器网络](network.md) · [运行期资产与 rootfs](assets-and-rootfs.md) · [checkpoint](checkpoint.md) · [合规测试](../../testing/conformance.md#gvisor-上游系统调用测试) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/go/pkg/sentry/extensions/`

**Sentry 基于上游 gVisor 的虚拟文件系统（VFS）、cgroupfs、网络栈（netstack）、宿主终端（host TTY）与普通 `memfd` 装配容器内核，并按容器声明的能力标签注册扩展字符设备与网络协议族。** 本页说明根挂载、宿主 Unix 域套接字（UDS）身份、虚拟 cgroup、伪终端（PTY）、多容器沙箱、全量扩展设备节点（含 `/dev/ntsync` 契约）以及内存文件与用量统计口径；网络栈详见[容器网络](network.md)，`/mnt/asl/` 资产装配详见[运行期资产与 rootfs](assets-and-rootfs.md)。

```mermaid
flowchart TB
    Spec["OCI Spec · Annotations · rootfs · assets"] --> Boot["boot.New · Runtime 内核装配"]
    Boot --> MNS["MountNamespace：decorfs 根 · /mnt/asl · /dev · /proc · /sys"]
    Boot --> CG["虚拟 cgroup v1/v2（/sys/fs/cgroup）"]
    Boot --> Net["初始 NetworkNamespace（见 network.md）"]
    Boot --> NS["多容器隔离：独立子 PID · Mount · UTS · IPC NS"]
    Boot --> Mem["动态内存文件：memfd_create + pgalloc MemoryFile"]
    Boot --> Dev["扩展虚拟设备与协议：/dev/xta64 · /dev/ntsync · /dev/dri · /dev/input · /dev/video · /dev/tpm · /dev/bus/usb · AF_BLUETOOTH · ShmExporter"]
```

---

## 根挂载与 `/dev` 装配

- **双层根装配**：创建 `MountNamespace` 时，Sentry 先挂一个只读且锁定（Locked）的空 `tmpfs` 作为不可更换的底层锚点，再通过 `MountDisconnected + ConnectMountAt` 把 `decorfs` 挂载为正式根目录（`MountNamespace.Root()` 返回顶层 `decorfs`）。这个空 `tmpfs` 不存放任何 rootfs 或资产数据，也不会触发写时复制（copy-up）；`PreparedMount` 直接把固定的宿主目录句柄交给根 inode，不需要额外的文件进程。
- **统一替换 `/dev`**：无论 OCI 配置里给 `/dev` 声明了什么文件系统类型，Sentry 一律替换成 gVisor 内置的 `dev` 设备文件系统（忽略原挂载选项），提供已注册的设备节点、`fd`/`stdin`/`stdout`/`stderr`/`ptmx` 符号链接以及 `shm`/`pts` 目录。Sentry 不执行 OCI 配置中的 `linux.devices`。
- **按需注入只读 `/run/udev`**：只要启用了任意依赖 udev 数据库的扩展设备（`virtgpu`/`vinput`、`v4l2` 摄像头/编解码、`vtpm`、`usb`），或宿主上报了电源快照（`power_supply`），`boot/mounts.go` 就会在 `spec.Mounts` 处理完之后挂载一层只读 `tmpfs` 到 `/run/udev`，并预先填好 `/run/udev/{control,data/*,tags/*}`（其中电源节点为 `/run/udev/data/+power_supply:*`）。这样既不会被 `--tmpfs /run` 盖掉，也能让未修改的 `libudev`、`libusb`、`libinput`、`tpm2-tss`、`UPower` 自动枚举出设备节点；当容器仅由被动 `power_supply` 触发 `/run/udev` 且用户挂载了只读 `/run`（如 `--tmpfs /run:ro`）时，仅记告警并跳过 `/run/udev`，不阻断容器启动。

---

## 宿主 UDS 的身份

在 [decorfs](../decorfs/overview.md) 中，容器内文件的自主访问控制（DAC）权限仍由 Sentry 按合成属性判断；而真正执行宿主 Unix 域套接字（UDS）操作（`connect`、`bind`、`accept`）时，会以真实的 Android App 身份直接调用内核，并原样保留真实 `errno`：

- 配置为 `HostUDS=all` 时使用宿主 endpoint；禁用或宿主限制创建时，改用 Sentry 内核里合成的 endpoint。监听器和已接受的连接各自跟随对应 FD 的生命周期存活。

---

## 虚拟 cgroup v1

Sentry 复用上游 `CgroupRegistry`（覆盖 `cpu`、`cpuacct`、`cpuset`、`devices`、`job`、`memory`、`pids` 控制器），为每个容器创建专属子 cgroup 并挂到 `/sys/fs/cgroup/{controller}`（OCI `type: cgroup` 提供 v1 视图，已有 cgroup2 保留原路径）。这套状态完全保存在容器 Kernel 内部，不会访问或改写 Android 宿主的 cgroup。

内核启动与 restore 时，Sentry 会读取宿主 `/proc/meminfo` 获取物理总内存，再取“宿主物理内存”和“OCI `linux.resources.memory.limit`”两者中较小的值，用来计算容器内的 `/proc/meminfo`、`sysinfo(2)` 以及未指定 `size=` 的 tmpfs 默认 50% 上限。这不会对底层 `MemoryFile` 强加硬性配额。

### cgroup 控制

- **读写控制文件**：`SentryControl.readCgroupControl(controller, groupPath, name)` 和 `writeCgroupControl(...)` 在容器运行和暂停状态下都能使用。在 v1 模式下，如果没挂 cgroup2 且上游 `cgroupInode.WriteControl` 拒绝写入 `pids.max` 或 `cpuset.cpus`，Sentry 会直接通过内部 controller mount 的 VFS 路径写入；v2 则直接走统一层级路径。
- **动态更新 `pids` 上限**：`SentryControl.updatePidsLimit(limit)` 把正整数上限写入容器 init 所在 cgroup v2 子组的 `pids.max`（对应 `runsc update --pids-limit`），在容器后续 `fork`/`clone` 时生效，不影响已经在运行的任务。

---

## 真实 PTY FD

- **容器内虚拟 PTY**：挂载 OCI `devpts` 时，默认把 `pts/ptmx` 的权限设为 `0666`（可由 `ptmxmode=` 覆写），允许容器内的普通用户通过 `/dev/ptmx` 分配终端。
- **直接导入宿主 PTY**：同 App UID 且同 SELinux 域的测试程序可以自己留着 PTY 主端，把副端打包为 `ParcelFileDescriptor` 作为 `start`/`exec` 的 stdio 传进来。Sentry 通过 gVisor `host.IsTTY` + `host.NewFD(IsTTY)` 把它直接导入为客体 TTY，不经过 CLI 文本流或 gRPC stdin 管道。
- **分层释放 FD 与不降级契约**：每次 Binder 调用 `start` 或 `exec` 时都会复制 stdio 句柄。调用层（App、`EngineService` 或 `DevToolsProvider`）在调用返回、失败或取消时必须立刻关闭自己这层的 `ParcelFileDescriptor`（PFD），Sentry 则通过 `detachFd` 移交给 Go 内核，这样 EOF 触发完全不依赖 Java GC。如果某个 `ioctl` 被宿主策略拒绝，直接保留真实错误，不做 `SIGSYS` 模拟，也不把 TTY 降级成普通管道。

---

## 多容器沙箱

默认情况下，主容器在根 PID 命名空间里以 PID 1 运行，且拒绝创建子容器。在 OCI annotation 中声明 `dev.asl.sandbox.multi-container=true`，即可为单个 Sentry 开启多容器沙箱（对标上游 `runsc`）：

- 启动前先对 `RootPIDNamespace` 调用 `ReserveInitTID()` 占位；主容器和通过 `CreateSubcontainer` 加入的子容器各自运行在独立的子 PID 命名空间里（也可按目标容器 ID 共享 PID 或 IPC 命名空间），`/proc` 和 `/dev/mqueue` 绑定到各自的命名空间。
- 沙箱内所有容器共享同一个初始网络命名空间，同时各自持有独立的 `MountNamespace`、`UTSNamespace`、`IPCNamespace` 与 `/{containerId}` cgroup 子目录。
- 主容器退出时不会向兄弟容器发 `SIGKILL`；只要沙箱里还有没销毁的子容器，Sentry 就保持运行。

---

## 虚拟设备节点

Sentry 公共层 `extensions/internal/hostdev/` 统一提供扩展设备所需的基础能力：点对点（P2P）D-Bus 拨号与错误/FD 辅助工具、`SeqpacketClient`、宿主页对齐工具 `HostPageRoundUp`、sysfs 构造器、`NETLINK_KOBJECT_UEVENT` 广播器与 `AhbBroker`（Android HardwareBuffer 共享通道）。

| 节点 / 接口 | 开启条件与职责 | 专题文档 |
|---|---|---|
| `/dev/xta64` | 始终注册。ARM64 上运行 x86/x64 程序的执行映像设备，同时服务 Linux ELF（Box64/Box32）和原生 ARM64 Wine PE DLL | [`/dev/xta64` 接口](../execution/x64-compat.md#devxta64-执行接口) · [Wine 仿真器](../execution/wine-compat.md) |
| `/dev/ntsync` | 始终注册。内置的 Linux NT 同步原语设备，供 Wine / Proton 使用 | [NT 同步设备](#nt-同步设备) |
| `/sys/class/power_supply/{AC,BAT0,hid-bat-*}` | 始终注册。由宿主 `BatteryManager` 与 API 31+ `InputDevice.getBatteryState()` 单向 `gobind` 推送，暴露标准 `sysfs-class-power` 属性、`/run/udev/data/+power_supply:*` 与 `NETLINK_KOBJECT_UEVENT`（`add`/`change`/`remove`），支持 checkpoint/restore | [checkpoint 与 restore](checkpoint.md) |
| `/dev/dri/card0` · `renderD128` | 开启 `dev.asl.virtgpu.socket` 时注册。VirtIO-GPU DRM 主节点（`226:0`）与渲染节点（`226:128`），支持 KMS、翻页（page-flip）、显示器信息（EDID）与热插拔 | [图形架构](../graphics/architecture.md) |
| `/dev/input/event0..6` | 随 `dev.asl.virtgpu.socket` 注册。7 个 `evdev` 虚拟输入设备（触摸屏、键盘、相对鼠标、绝对鼠标、直触手写笔、外接数位板、虚拟触控板） | [输入与外接投屏](../graphics/input-and-external.md) |
| `/dev/video0..N` | 开启 `dev.asl.camera.socket` 时注册。V4L2 Capture 虚拟摄像头（`81:0..N`，覆盖后摄、前摄与外接摄像头） | [摄像头子系统](../media/camera.md) |
| `/dev/video32` · `video33` | 开启 `dev.asl.codec.socket` 时注册。V4L2 M2M 硬件视频解码（`81:32`）与编码（`81:33`）设备 | [硬件视频编解码](../media/codec.md) |
| `/dev/tpm0` · `tpmrm0` | 开启 `dev.asl.tpm.socket` 时注册。虚拟 TPM 2.0 原始帧设备（`10:224`）与内核资源管理器（`{dyn}:65536`） | [虚拟 TPM 2.0](../devices/tpm.md) |
| `/sys/class/bluetooth/hci0` · `AF_BLUETOOTH` | 开启 `dev.asl.bluetooth.socket` 时注册。提供 `BTPROTO_{HCI,L2CAP,RFCOMM}` 协议支持；未开启时调用 `socket(AF_BLUETOOTH)` 返回 `EAFNOSUPPORT` | [虚拟蓝牙](../devices/bluetooth.md) |
| `/dev/bus/usb/{BBB}/{DDD}` | 开启 `dev.asl.usb=true` 时注册。同进程内通过 `gobind` 直连 `UsbManager`，暴露 `189:*` 设备节点、虚拟 Root Hub、动态 sysfs/udev 与热插拔 uevent | [USB 直通](../devices/usb.md) |
| `ShmExporter`（`dev.asl.Shm1`） | 开启 `dev.asl.inference.socket` 时启用。将容器 `/dev/shm` 文件提升并导出为宿主 `memfd`，供宿主服务零拷贝推理 | [宿主加速推理](../inference/overview.md) |

---

## NT 同步设备

**无需 Android 宿主内核模块，Sentry 在 `extensions/ntsync` 内直接提供了标准 `/dev/ntsync` 字符设备（权限 `0666`，主设备号动态分配）。** 它按照原版 Linux `drivers/misc/ntsync.c` 的用户态接口（UAPI），完整实现了 Windows NT 信号量、递归互斥量与事件原语。测试口径与上游来源见 [Linux `ntsync` 设备测试](../../testing/conformance.md#linux-ntsync-设备测试)（[测试输入来源](../../testing/conformance.md#测试输入来源)）。

| 维度 | 契约与语义 |
|---|---|
| 实例与对象作用域 | 每次 `open(/dev/ntsync)` 创建独立实例（`dup`、`fork` 或 `SCM_RIGHTS` 传递的 FD 共享原实例）。创建 `ioctl` 返回带 `FD_CLOEXEC` 标志的匿名 FD；单次等待只允许传入同一实例创建的对象，跨实例直接返回 `EINVAL` |
| 原语语义 | **信号量**：32 位计数与上限，计数溢出报 `EOVERFLOW`。**互斥量**：由显式 owner 递归获取，错 owner 操作报 `EPERM`，经 `MUTEX_KILL` 标记死亡后下次获取返回 `EOWNERDEAD`。**事件**：支持自动重置、手动重置与原子 `pulse` |
| 多对象等待与中断 | **`WAIT_ANY`**：最多等 64 个普通对象，允许重复，按索引顺序原子获取一个。**`WAIT_ALL`**：只有全部对象同时可获取时才一次性提交，包含 alert 在内只要有重复对象就报 `EINVAL`。alert 触发时输出索引等于普通对象总数。支持客体 MONOTONIC / REALTIME 绝对纳秒期限（`UINT64_MAX` 表示无限等待，超时报 `ETIMEDOUT`），支持信号中断与 `SA_RESTART`（已经提交的获取优先返回成功，不会被并发信号或超时盖掉） |
| 错误、锁与快照 | 未知 `ioctl` 报 `ENOTTY`，非法标志、非零填充字段（pad）或零 owner 报 `EINVAL`，输出拷贝失败报 `EFAULT` 且不回滚已提交状态。普通操作只持对象锁，遇到 `WAIT_ALL` 时升级持实例协调锁，并在锁外完成拷贝与睡眠。全对象标注 `+stateify savable`，支持 [checkpoint 与 restore](checkpoint.md)（上游 gVisor 尚未支持 `CLONE_NEWTIME`，时间命名空间子项按原规则跳过） |

---

## 内存文件与用量

**动态内存文件全部直接调用 `memfd_create` 创建普通 `memfd`。失败时直接返回真实错误，不做磁盘后端或普通文件降级，也不用 `ASharedMemory_create`。** `memfd` 通过 `ftruncate` 扩缩大小，再以 `MAP_SHARED` 跨进程共享；各方解除映射并关闭最后一个 FD 后，内核立刻回收内存。

| 内存对象 | 载体与交付 | 生命周期与回收 |
|---|---|---|
| `asl` 共享协议区 | 共享 `pgalloc.MemoryFile`（`"asl-memory"`），每个 `AddressSpace` 按 `16 KiB` 对齐分配 `ProtocolBytes`（`0x814000`），经 `IExecutor.attach` 交付 | 引用归零并完成 [executor Binder 死亡确认](../process/lifecycle.md#最终退役)后归还区间 |
| guest / `tmpfs` `MemoryFile` | 普通 `memfd` + 上游 `pgalloc`（不启用 `DiskBackedFile`），通过[映射文件协议](../ipc/executor-channel.md#映射文件协议与闲置缓存)批量交付复用 | 16 KiB 宿主页上的 `DelayedEvictionManual`、`subreleased16k` 空洞归并，以及 48 MiB 共享不可变相位重对齐缓存（`PhaseCache`）见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容) |
| JIT code arena | executor 私有普通 `memfd`（64 MiB 稀疏 L1 Arena） | 随 W^X 发布与整窗 `munmap` 回收，见[缓存与代码一致性](../execution/cache-and-coherence.md) |
| [共享内存字节通道](../ipc/binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) | Sentry 创建 8 x 16 KiB 环形 `memfd`，随控制 socket 一起交付给消费方 | 流结束或取消后，随 FD 关闭与解映射立即释放 |
| DBT 持久缓存 | 普通磁盘文件（`code_cache/shim/{group}/`），采用 `SHC3` 跨进程无锁 `MAP_SHARED` 哈希表 `.table` + 追加 Zstd 压缩 `.data` | 不是 `memfd`，由 executor 缓存线程读写并在进程间共享页缓存，详见[缓存与代码一致性](../execution/cache-and-coherence.md) |

### 容器内存用量口径

CLI 和 UI 通过 `SentryControl.memoryUsage(full)` 调用 gVisor `control.Usage.Collect` 查询运行中或暂停中容器的内存用量（容器未启动或已退出直接报错）。默认读取 `MemoryFile` 已分配字节（`Unknown`）与记账 `Mapped`；传入 `full=true` 时按 gVisor 类别细拆并沿用上游扫描限频。该口径只涵盖 gVisor 记账内存，Android 进程 RSS 与 executor JIT 容量另有独立口径。
