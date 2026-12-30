# 容器内核装配、设备与内存

[文档目录](../../README.md) · [容器网络](network.md) · [运行期资产与 rootfs](assets-and-rootfs.md) · [checkpoint](checkpoint.md) · [合规测试](../../testing/conformance.md#gvisor-上游系统调用测试) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/go/pkg/sentry/extensions/`

**Sentry 使用上游 gVisor VFS、cgroupfs、netstack、host TTY 与普通 `memfd` 装配容器内核，并按容器标签注册扩展字符设备与协议族。** 本页涵盖根挂载、宿主 UDS 身份、虚拟 cgroup、PTY、多容器沙箱、全量扩展设备节点（含 `/dev/ntsync` 契约）以及内存文件与用量口径；网络栈见[容器网络](network.md)，`/mnt/asl/` 资产装配见[运行期资产与 rootfs](assets-and-rootfs.md)。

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

- **双层根装配**：`MountNamespace` 以只读、Locked 的空 `tmpfs` 作不可更换底层锚点，再经 `MountDisconnected + ConnectMountAt` 将 `decorfs` 挂为正式根（`MountNamespace.Root()` 返回顶层 `decorfs`）。空 `tmpfs` 不存放任何 rootfs 或资产数据，也不执行 copy-up；`PreparedMount` 直接把固定宿主句柄交给根 inode，无独立文件进程。
- **统一 `/dev` 替换**：OCI 声明挂载在 `/dev` 的文件系统不论原类型，一律替换为 gVisor `dev` 设备文件系统（忽略原挂载选项），提供已注册设备节点、`fd`/`stdin`/`stdout`/`stderr`/`ptmx` 链接及 `shm`/`pts` 目录；Sentry 不执行 OCI `linux.devices`。
- **只读 `/run/udev` 注入**：启用任意依赖 udev 数据库的扩展设备（`virtgpu`/`vinput`、`v4l2` 摄像头/编解码、`vtpm`、`usb`）时，`boot/mounts.go` 在 `spec.Mounts` 之后挂只读 `tmpfs` `/run/udev` 并预填 `/run/udev/{control,data/c*,tags/*}`，防止 `--tmpfs /run` 遮盖，使未修改 `libudev`/`libusb`/`libinput`/`tpm2-tss` 自动枚举设备节点。

---

## 宿主 UDS 的身份

在 [decorfs](../decorfs/overview.md) 中，guest DAC 仍在 Sentry 内按合成属性判断，而实际宿主 socket 操作（`connect`/`bind`/`accept`）以真实 Android App 身份直调内核并原样保留真实 `errno`：

- `HostUDS=all` 使用宿主 endpoint；禁用或宿主创建受限时使用 Sentry 内合成 endpoint，listener 与已接受连接沿各自 FD 生命周期存活。

---

## 虚拟 cgroup v1

Sentry 复用上游 `CgroupRegistry`（`cpu`、`cpuacct`、`cpuset`、`devices`、`job`、`memory`、`pids`）为每个容器创建专属子 cgroup 并挂至 `/sys/fs/cgroup/{controller}`（OCI `type: cgroup` 提供 v1 视图，现有 cgroup2 保留原路径）。全部状态仅存于容器 Kernel，不访问或改写 Android 宿主 cgroup。

内核引导与 restore 时，Sentry 从宿主 `/proc/meminfo` 读取物理总内存，将 `/proc/meminfo`、`sysinfo(2)` 及未设 `size=` 的 tmpfs 缺省 50% 上限按“宿主物理内存与 OCI `linux.resources.memory.limit` 较小值”计算，不对底层 `MemoryFile` 施加硬配额。

### cgroup 控制

- **读写控制文件**：`SentryControl.readCgroupControl(controller, groupPath, name)` 与 `writeCgroupControl(...)` 在运行与暂停态均可用。v1 下当未挂 cgroup2 且上游 `cgroupInode.WriteControl` 拒绝 `pids.max`/`cpuset.cpus` 时，直接经内部 controller mount 的 VFS 路径写入；v2 使用统一层级路径。
- **`pids` 上限更新**：`SentryControl.updatePidsLimit(limit)` 将正整数写入 guest init 所在 cgroup v2 子组的 `pids.max`（`runsc update --pids-limit`），在 guest `fork`/`clone` 时生效且保留现有任务。

---

## 真实 PTY FD

- **容器内虚拟 PTY**：挂载 OCI `devpts` 时默认将 `pts/ptmx` 设为 `0666`（可由 `ptmxmode=` 覆写），允许普通 guest 用户经 `/dev/ptmx` 分配终端。
- **宿主 PTY 导入**：App UID / 同 SELinux 域测试夹具可保留主端并将副端作 `start`/`exec` 的 stdio `ParcelFileDescriptor` 交付，经 gVisor `host.IsTTY` + `host.NewFD(IsTTY)` 导入为 guest TTY（不经过 CLI 文本流或 gRPC stdin 管道）。
- **分层 FD 释放与无降级契约**：`start`/`exec` 的 stdio 在每次 Binder 调用时复制；调用层（App / `EngineService` / `DevToolsProvider`）在返回、失败或取消时立即关闭本层 PFD，Sentry 经 `detachFd` 移交 Go，EOF 不依赖 Java GC。受宿主策略拒绝的 ioctl 保留真实错误，不做 `SIGSYS` 模拟或 TTY 降级。

---

## 多容器沙箱

OCI annotation `dev.asl.sandbox.multi-container=true` 为单个 Sentry 启用多容器沙箱（对标上游 `runsc`）：

- 启动前对 `RootPIDNamespace` 调用 `ReserveInitTID()`，主容器与经 `CreateSubcontainer` 加入的子容器各自运行在独立子 PID 命名空间（也可按目标容器 ID 共享 PID 或 IPC 命名空间）；`/proc` 与 `/dev/mqueue` 绑定各自命名空间。
- 全部容器共享同一初始网络命名空间，同时各自持有独立的 `MountNamespace`、`UTSNamespace`、`IPCNamespace` 与 `/{containerId}` cgroup 子目录。
- 主容器退出不向兄弟容器发 `SIGKILL`；只要沙箱内仍有未销毁子容器，Sentry 保持运行。未声明该 annotation 时主容器在根 PID 命名空间以 PID 1 运行并拒绝创建子容器。

---

## 虚拟设备节点

Sentry 公共层 `extensions/internal/hostdev/` 统一提供 P2P D-Bus 拨号与错误/FD 辅助、`SeqpacketClient`、`HostPageRoundUp` 对齐工具、sysfs 构造器、`NETLINK_KOBJECT_UEVENT` 广播器与 `AhbBroker`。

| 节点 / 接口 | 开启条件与职责 | 专题文档 |
|---|---|---|
| `/dev/xta64` | 始终注册；A64 -> x86/x64 执行映像设备，同时服务 Linux ELF（Box64/Box32）与原生 ARM64 Wine PE DLL | [`/dev/xta64` 接口](../execution/x64-compat.md#devxta64-执行接口) · [Wine 仿真器](../execution/wine-compat.md) |
| `/dev/ntsync` | 始终注册；内置 Linux NT 同步原语设备，供 Wine/Proton 使用 | [NT 同步设备](#nt-同步设备) |
| `/dev/dri/card0` · `renderD128` | `dev.asl.virtgpu.socket`；VirtIO-GPU DRM 主/渲染节点（`226:0`/`226:128`），支持 KMS、page-flip、EDID 与热插拔 | [图形架构](../graphics/architecture.md) |
| `/dev/input/event0..6` | 随 `dev.asl.virtgpu.socket`；7 节点 `evdev` 虚拟输入设备（触摸屏、键盘、相对/绝对鼠标、直触手写笔、外接数位板、虚拟触控板） | [输入与外接投屏](../graphics/input-and-external.md) |
| `/dev/video0..N` | `dev.asl.camera.socket`；V4L2 Capture 虚拟摄像头（`81:0..N`，后摄/前摄/外接） | [摄像头子系统](../media/camera.md) |
| `/dev/video32` · `video33` | `dev.asl.codec.socket`；V4L2 M2M 硬件视频解码（`81:32`）与编码（`81:33`） | [硬件视频编解码](../media/codec.md) |
| `/dev/tpm0` · `tpmrm0` | `dev.asl.tpm.socket`；虚拟 TPM 2.0 原始帧（`10:224`）与内核资源管理器（`{dyn}:65536`） | [虚拟 TPM 2.0](../devices/tpm.md) |
| `/sys/class/bluetooth/hci0` · `AF_BLUETOOTH` | `dev.asl.bluetooth.socket`；提供 `BTPROTO_{HCI,L2CAP,RFCOMM}`，未启用时 `socket(AF_BLUETOOTH)` 报 `EAFNOSUPPORT` | [虚拟蓝牙](../devices/bluetooth.md) |
| `/dev/bus/usb/{BBB}/{DDD}` | `dev.asl.usb=true`；同进程经 `gobind` 直连 `UsbManager`，暴露 `189:*`、虚拟 Root Hub、动态 sysfs/udev 与热插拔 uevent | [USB 直通](../devices/usb.md) |
| `ShmExporter`（`dev.asl.Shm1`） | `dev.asl.inference.socket`；将容器 `/dev/shm` 文件晋升并导出为宿主 `memfd` 供零拷贝推理 | [宿主加速推理](../inference/overview.md) |

---

## NT 同步设备

**无需 Android 宿主内核模块，Sentry 在 `extensions/ntsync` 内置提供标准 `/dev/ntsync` 字符设备（权限 `0666`，主设备号动态分配），以原版 Linux `drivers/misc/ntsync.c` UAPI 实现 Windows NT 信号量、递归互斥量与事件原语。** 测试口径与上游来源见[Linux `ntsync` 设备测试](../../testing/conformance.md#linux-ntsync-设备测试)（[测试输入来源](../../testing/conformance.md#测试输入来源)）。

| 维度 | 契约与语义 |
|---|---|
| 实例与对象作用域 | 每次 `open(/dev/ntsync)` 创建独立实例（`dup`/`fork`/`SCM_RIGHTS` 共享原实例）；创建 ioctl 返回带 `FD_CLOEXEC` 的匿名 FD；单次等待仅允许同一实例创建的对象，跨实例返回 `EINVAL` |
| 原语语义 | **信号量**：32 位计数/上限，溢出报 `EOVERFLOW`；**互斥量**：显式 owner 递归获取，错 owner 报 `EPERM`，`MUTEX_KILL` 标记死亡后下次获取返回 `EOWNERDEAD`；**事件**：支持自动重置、手动重置与原子 `pulse` |
| 多对象等待与中断 | `WAIT_ANY`（最多 64 普通对象，允许重复，按索引顺序原子获取一个）；`WAIT_ALL`（全部同时可获取才提交，含 alert 在内重复对象报 `EINVAL`）；alert 输出索引等于普通对象数；支持 guest MONOTONIC/REALTIME 绝对纳秒期限（`UINT64_MAX` 无限等待，超时 `ETIMEDOUT`）及信号中断/`SA_RESTART`（已提交获取优先于并发信号/超时） |
| 错误、锁与快照 | 未知 ioctl 报 `ENOTTY`，非法标志/非零 pad/零 owner 报 `EINVAL`，输出拷贝失败报 `EFAULT` 且不回滚已提交状态。普通操作仅持对象锁，存在 `WAIT_ALL` 时升级实例协调锁并在锁外完成拷贝与睡眠；全对象标注 `+stateify savable` 支持 [checkpoint 与 restore](checkpoint.md)（上游 gVisor 尚未支持 `CLONE_NEWTIME`，时间命名空间子项按原规则跳过） |

---

## 内存文件与用量

**动态内存文件全部直接调用 `memfd_create` 创建普通 `memfd`，失败直接返回真实错误，无磁盘后端、普通文件降级或 `ASharedMemory_create`。** `memfd` 通过 `ftruncate` 扩缩并经 `MAP_SHARED` 跨进程共享，各方解映射并关闭最后 FD 后由内核立即回收。

| 内存对象 | 载体与交付 | 生命周期与回收 |
|---|---|---|
| `asl` 共享协议区 | 共享 `pgalloc.MemoryFile`（`"asl-memory"`），每 `AddressSpace` 以 `16 KiB` 对齐分配 `ProtocolBytes`（`0x814000`），经 `IExecutor.attach` 交付 | 引用归零并完成[executor Binder 死亡确认](../process/lifecycle.md#最终退役)后归还区间 |
| guest / `tmpfs` `MemoryFile` | 普通 `memfd` + 上游 `pgalloc`（不启用 `DiskBackedFile`）；经[映射文件协议](../ipc/executor-channel.md#映射文件协议与闲置缓存)批量交付复用 | 16 KiB 宿主页上的 `DelayedEvictionManual`、`subreleased16k` 空洞归并及 48 MiB 共享不可变相位重对齐缓存（`PhaseCache`）机制见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容) |
| JIT code arena | executor 私有普通 `memfd`（64 MiB 稀疏 L1 Arena） | 随 W^X 发布与整窗 `munmap` 回收，见[缓存与代码一致性](../execution/cache-and-coherence.md) |
| [共享内存字节通道](../ipc/binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) | Sentry 创建 8 x 16 KiB 环形 `memfd`，随控制 socket 交付消费方 | 流结束或取消后随 FD 与映射立即释放 |
| DBT 持久缓存 | 普通文件（`code_cache/shim/{group}/`），`SHC3` 跨进程无锁 `MAP_SHARED` 哈希表 `.table` + 追加 Zstd `.data` | 非 `memfd`，由 executor 缓存线程读写并在进程间共享页缓存，详见[缓存与代码一致性](../execution/cache-and-coherence.md) |

### 容器内存用量口径

CLI 与 UI 通过 `SentryControl.memoryUsage(full)` 调用 gVisor `control.Usage.Collect` 查询运行或暂停中容器的内存用量（未启动或已退出返回错误）：默认读取 `MemoryFile` 已分配字节（`Unknown`）与记账 `Mapped`，`full=true` 按 gVisor 类别拆分并沿用上游扫描限频。该口径仅涵盖 gVisor 记账内存，Android 进程 RSS 与 executor JIT 容量另有独立口径。
