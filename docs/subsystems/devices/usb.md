# USB 原始设备直通（USB Passthrough）

[文档目录](../../README.md) · [内核能力](../kernel/capabilities.md) · [总体架构](../../architecture/overview.md) · [模块职责](../../architecture/modules.md) · [运行指南](../../guide/running.md)

> 对应代码：`runtime/usb/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/usb/`

**ASL 为开启 `dev.asl.usb=true` 的容器提供基于公开 Android `UsbManager` 与内核 `usbdevfs` FD 的 USB 原始设备直通（零 root、零 Shizuku、零 `@hide` 反射）。** 容器内直接暴露动态维护的 `/dev/bus/usb/<BBB>/<DDD>`（`189:*`）字符设备、`/sys/devices/platform/asl-usb` + `/sys/bus/usb/devices/*` + `/sys/dev/char/189:*` 动态 sysfs、`/run/udev/{data,tags}` 与 `NETLINK_KOBJECT_UEVENT` 热插拔广播，使未修改的 `libusb` 生态（`lsusb`、`adb`、`fastboot`、`OpenOCD`、`ST-Link`、`dfu-util`、`RTL-SDR`、`gphoto2`、`pcscd`/`ccid` 等）开箱运行；未声明该注解的容器不暴露任何 USB 节点。

## 整体架构

USB 直通遵循“控制面经 P2P D-Bus、数据面直通内核 `usbdevfs` FD”的零中转设计：

- **宿主 `UsbRole`（控制面）**：按需共享单例角色（`RoleKey("usb")`、`RoleLaunchPolicy.SharedSingleton(EmptyArgument)`、`retainSelf = true`，零活跃会话与租约满 60 秒自动退出）。Kotlin 侧通过 `UsbDeviceMonitor` 监听 `ACTION_USB_DEVICE_{ATTACHED,DETACHED}`，通过 `UsbPermissionCoordinator` 执行按 `deviceId` 单飞去重的 `UsbManager.requestPermission` 授权，并在打开设备时通过 `UsbDeviceConnection.getFileDescriptor()` 取得真实 Android Linux 内核 `usbdevfs` FD，同时按需持有 `connectedDevice` FGS 租约。
- **Rust `libasl.usb.so`（契约服务）**：在 `<dataDir>/run/usb/usb.sock` 运行无 `dbus-daemon` 的 P2P D-Bus 服务（`dev.asl.Usb1` at `/dev/asl/Usb`，SASL `EXTERNAL` 鉴权），向 Sentry 广播 `DeviceAdded`/`DeviceUpdated`/`DeviceRemoved`，并在 `OpenDevice` 中通过 `SCM_RIGHTS` 将 `dup(FD_CLOEXEC)` 后的内核 `usbdevfs` FD 直接交付 Sentry，同时将租约绑定至该条 D-Bus 连接生命周期。
- **Sentry `extensions/usb`（零中转数据面）**：接收内核 `usbdevfs` FD 后，直接在 Sentry 进程内执行 `USBDEVFS_*` ioctl，并通过 `fdnotifier` epoll 与进程外 `mmap` 的 off-heap URB 缓冲池承载异步 `SUBMITURB` / `DISCARDURB` / `REAPURB`（含 Bulk、Interrupt、Control 与 Isochronous）与可中断同步 `CONTROL`/`BULK`。数据面不经 Java `UsbRequest` 或 D-Bus 二次拷贝。
- **自愈重建**：若 `UsbRole` 因空闲退出或被系统回收，Sentry 在下一次建链遇 `ENOENT` / `ECONNREFUSED` 时经 `EnsureSingleton("usb")` 自动拉起并重同步设备快照。

```mermaid
flowchart LR
    subgraph Guest["容器进程（libusb / lsusb / adb / OpenOCD）"]
        App["/dev/bus/usb/BBB/DDD (189:*)<br/>/sys/bus/usb/devices/* · /run/udev · uevent"]
    end
    subgraph Sentry["Sentry Employee（Go 内核扩展 · 零中转数据面）"]
        VFS["动态 devtmpfs · DynamicDirProvider sysfs<br/>原子 /run/udev · NETLINK_KOBJECT_UEVENT"]
        Data["pkg/sentry/extensions/usb<br/>直调内核 USBDEVFS_* ioctl · fdnotifier epoll<br/>off-heap mmap URB 池（64 MiB/FD 上限）"]
    end
    subgraph Host["UsbRole 按需单例 Employee（Kotlin + Rust）"]
        Native["libasl.usb.so（Rust + Tokio + zbus + UniFFI 0.33）<br/>&lt;dataDir&gt;/run/usb/usb.sock（P2P D-Bus dev.asl.Usb1）<br/>设备状态 · 稳定端口槽位 · 合成描述符 · 连接级租约"]
        Kt["UsbRole（Kotlin UsbHost）<br/>UsbDeviceMonitor · UsbPermissionCoordinator<br/>UsbSessionHost · connectedDevice FGS 租约"]
    end
    SDK["Android 公开 UsbManager API<br/>requestPermission · openDevice · getFileDescriptor()"]
    Kernel["Android Linux 内核 usbdevfs"]

    App -->|open / read / ioctl / poll| Data
    App -->|sysfs / udev / netlink| VFS
    Data <-->|"P2P D-Bus + SCM_RIGHTS<br/>真实 usbdevfs FD"| Native
    Data -.->|"in-process SYS_IOCTL + epoll"| Kernel
    Native <-->|"UniFFI 0.33 async UsbHost"| Kt
    Kt <--> SDK
    SDK -.-> Kernel
```

## OCI 注解与启用方式

| 注解 | 允许值 | 行为 |
| --- | --- | --- |
| `dev.asl.usb` | `"true"` / `"false"`（缺省关闭） | 为独立容器启用动态 `/dev/bus/usb`、`/sys/devices/platform/asl-usb`、`/sys/bus/usb/devices/*`、`/sys/dev/char/189:*`、`/run/udev` 与 uevent 热插拔，并经 `UsbDriver` SPI（归属可选 `split_usb`）连接 `UsbRole`。未知值报错，不支持共享网络子容器，缺包抛出 `FeatureNotInstalledException` |
| `dev.asl.usb.socket` | 宿主机绝对路径 | 内部注解，由 `EngineRole` 在 `sentrySpec` 中填充为 `<dataDir>/run/usb/usb.sock` 供 Sentry 连接 |

```sh
# 通过 Docker CLI 启用容器 USB 原始设备直通
docker --context asl run -it --rm \
  --label dev.asl.usb=true \
  ubuntu:24.04 bash
```

启用 `dev.asl.usb=true` 的容器调用 `checkpoint` 时，Sentry 在检查阶段直接拒绝并返回错误——实时内核 `usbdevfs` FD 与在途 URB 不可跨快照迁移。

## 协议映射、ioctl 与能力边界

| 能力域 | Guest Linux 接口 | 宿主 / Sentry 实现与边界 |
| --- | --- | --- |
| **零弹窗列举** | `open("/dev/bus/usb/BBB/DDD", O_RDONLY)`、`read`/`pread`/`lseek`、`/sys/bus/usb/devices/*`、`/run/udev/data/c189:*` | 由 `UsbManager.getDeviceList()` + 合成/缓存描述符直接服务，不触发 Android 权限弹窗；每条活跃总线附带只读虚拟 Root Hub（`001`）供 `lsusb -t` / `libusb` 遍历 |
| **首次读写授权** | `open("/dev/bus/usb/BBB/DDD", O_RDWR)` | 经 `OpenDevice(device_id, true)` 触发 `UsbPermissionCoordinator` 单飞系统弹窗（宿主弹窗 60 s 超时、Sentry 侧 90 s 上限，且可被客体 `SIGKILL` 经 `Task.Block` 中断）；拒绝映射为 `EACCES`，设备拔出映射为 `ENODEV`；首次打开成功后自动回填硬件真实 `rawDescriptors` 与 `serial` 至 sysfs |
| **异步 URB 引擎** | `USBDEVFS_SUBMITURB`、`DISCARDURB`、`REAPURB`、`REAPURBNDELAY`、`poll`/`epoll` | 支持 Bulk、Interrupt、Control 与 Isochronous；使用 off-heap `mmap` 桶化缓冲池隔离 Go GC 指针移动（单 URB ≤ 16 MiB、单 FD 在途 ≤ 64 MiB、ISO ≤ 2048 包）；关闭 FD 时先移除 `fdnotifier` 再 `close(hostFD)` 等内核同步 `usb_kill_urb` 后再 `munmap` |
| **同步传输** | `USBDEVFS_CONTROL`、`USBDEVFS_BULK` | 内部统一降级为可中断异步 URB，避免 `timeout=0` 或阻塞端点卡死容器停止/信号投递 |
| **控制与接口操作** | `CLAIMINTERFACE`、`RELEASEINTERFACE`、`SETINTERFACE`、`SETCONFIGURATION`、`CLEAR_HALT`、`RESETEP`、`RESET`、`GETDRIVER`、`DISCONNECT_CLAIM`、`IOCTL`（限 `DISCONNECT`/`CONNECT`）、`ALLOC_STREAMS`、`FREE_STREAMS`、`DROP_PRIVILEGES`、`CONNECTINFO`、`CONNINFO_EX`、`GET_SPEED`、`GET_CAPABILITIES` | 直接转发至宿主 `usbdevfs` FD；`GET_CAPABILITIES` 显式屏蔽 `USBDEVFS_CAP_MMAP`（`0x20`）与 `USBDEVFS_CAP_SUSPEND`（`0x100`），引导 `libusb` 走标准 `SUBMITURB` 路径 |
| **热插拔通知** | `NETLINK_KOBJECT_UEVENT`（group 1 内核 + group 2 `libudev`） | 插拔时原子更新所有沙箱 `MountNamespace` 的 `/dev/bus/usb/*`、`/dev/char/189:*`、`/run/udev/{data,tags}` 并广播 `add`/`change`/`remove` uevent；基于 `3rdparty/gvisor` 的按条目代际失效 `DynamicDirProvider` 确保兄弟设备插拔不失效存活 dentry |
| **不支持 / 宿主受限项** | `mmap` 零拷贝（`USBDEVFS_CAP_MMAP`）、`DISCSIGNAL`、`FORBID/ALLOW_SUSPEND`、`WAIT_FOR_RESUME`、内核已占用设备的驱动解绑 | `mmap` 返回 `ENODEV`，异步信号/挂起 ioctl 返回 `EOPNOTSUPP`；对被 Android 内核驱动占用的接口（如部分 USB 音频/存储），`USBDEVFS_DISCONNECT` 是否允许取决于 OEM SELinux 策略，拒绝时原样透传 `EACCES`/`EBUSY` |

## 权限、FGS 与生命周期

- **无常驻危险权限**：USB 直通不新增运行时 `Manifest.permission`，仅在 `runtime/usb/kotlin/src/main/AndroidManifest.xml` 声明 `<uses-feature android:name="android.hardware.usb.host" android:required="false" />` 与 `FOREGROUND_SERVICE_CONNECTED_DEVICE`（由 `app/BUILD.bazel` 聚合至 `base`）。
- **`connectedDevice` 前台服务租约**：首个设备租约激活时，`UsbRole` 经 `EmployeeEnvironment.acquireForegroundService(FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)` 租借后台维持能力，最后一个租约释放后归还。
- **连接级租约回收与 60 s 空闲退出**：每个 Sentry 容器与 `usb.sock` 维持一条持久 P2P D-Bus 连接；`UsbSessionHost` 通过 `F_DUPFD_CLOEXEC` 复制内核 `usbdevfs` FD 交付 Rust 并立即释放 Java `UsbDeviceConnection`（内核 `struct file` 由 Sentry 持有的 FD 保活）。容器关闭 FD 时显式调用 `CloseDevice(lease_id)`，容器异常退出或断链时 Rust 立即回收该连接名下全部租约以更新活跃计数与 FGS 租约；当活跃连接与租约同时归零满 60 秒后，`UsbRole` 自动退出并经 `NativeUsbSession.shutdown()` 断开回调环。

## 模块与契约索引

| 位置 | 职责 |
| --- | --- |
| `3rdparty/gvisor/pkg/sentry/fsimpl/sys/{custom,sys}.go` | 树内通用 `DynamicDirProvider`（`EntryValid`/`Lookup`/`List`）与 `CustomSysfs.DevCharProvider`，支持按条目代际失效的实时 sysfs 目录与 `/sys/dev/char` 合并 |
| `contracts/dbus/src/usb.rs` | `dev.asl.Usb1`（`/dev/asl/Usb`）P2P D-Bus 单源契约与自动生成 Go 客户端 |
| `runtime/sentry/go/pkg/sentry/extensions/usb/` | Sentry USB 扩展：`Hub` 状态与热插拔循环、P2P D-Bus 客户端、动态 `/dev/bus/usb`、sysfs/udev/uevent、`usbdevFD`、`USBDEVFS_*` ioctl 与 off-heap URB 缓冲池 |
| `runtime/usb/rust/` | `libasl.usb.so`：P2P D-Bus 服务端、稳定端口分配、描述符合成、连接级租约管理与 `UsbHost` UniFFI 异步回调契约 |
| `runtime/usb/kotlin/` | `UsbRole` 按需单例、`UsbDriver` SPI、`UsbDeviceMonitor`、`UsbPermissionCoordinator`、`UsbDeviceMapper` 与 `UsbSessionHost` |
| `tests/interop/usb_interop_test.go` | Go Sentry `extensions/usb` ↔ Rust `usb_interop_server` 跨语言互操作测试 |
