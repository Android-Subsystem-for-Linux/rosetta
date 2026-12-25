# USB 原始设备直通（USB Passthrough）

[文档目录](../../README.md) · [内核能力](../kernel/capabilities.md) · [总体架构](../../architecture/overview.md) · [模块职责](../../architecture/modules.md) · [运行指南](../../guide/running.md)

> 对应代码：`runtime/sentry/kotlin/src/main/kotlin/com/github/asl/sys/sentry/usb/` · `runtime/sentry/go/pkg/hosted/proxy/usb_host.go` · `runtime/sentry/go/pkg/roles/sentry/usb_android_arm64.go` · `runtime/sentry/go/pkg/sentry/extensions/usb/`

**ASL 为开启 `dev.asl.usb=true` 的容器提供内置于 `base` 与 `sentry` 进程的 USB 原始设备直通（基于公开 Android `UsbManager` 与内核 `usbdevfs` FD，零 root、零 Shizuku、零 `@hide` 反射、无需额外 Split APK 或独立进程）。** 容器内直接暴露动态维护的 `/dev/bus/usb/<BBB>/<DDD>`（`189:*`）字符设备、`/sys/devices/platform/asl-usb` + `/sys/bus/usb/devices/*` + `/sys/dev/char/189:*` 动态 sysfs、`/run/udev/{data,tags}` 与 `NETLINK_KOBJECT_UEVENT` 热插拔广播，使未修改的 `libusb` 生态（`lsusb`、`adb`、`fastboot`、`OpenOCD`、`ST-Link`、`dfu-util`、`RTL-SDR`、`gphoto2`、`pcscd`/`ccid` 等）开箱运行；未声明该注解的容器不初始化任何 USB 监听器或节点。

## 整体架构

USB 直通遵循“同进程 `gobind` 单跳控制面 + 直调内核 `usbdevfs` FD 零中转数据面”设计，全链路只维护唯一一份设备注册表：

- **Sentry Kotlin `UsbHostSession`（进程内控制面）**：仅在独立根容器声明 `dev.asl.usb=true` 时由 `SentryService` 懒创建（归属 `base.apk`，零第三方 `.so`）。通过 `UsbDeviceMonitor` 先注册 `ACTION_USB_DEVICE_{ATTACHED,DETACHED}` 广播再读 `UsbManager.getDeviceList()` 采集初始快照，借有序 `Channel` 零丢失推送至 Go 侧；通过 `UsbPermissionCoordinator` 执行按 `deviceId` 单飞去重、串行排队、拔出即时唤醒、拒绝抑制与超时退避的 `UsbManager.requestPermission` 授权（广播 Action 绑定进程 PID 与实例序号，避免同 UID 下多 `sentry` 进程交叉误收）；打开设备时用 `ParcelFileDescriptor.fromFd(conn.fileDescriptor)`（底层 `F_DUPFD_CLOEXEC`）复制内核 `usbdevfs` open file description 后立即关闭 `UsbDeviceConnection`，并按进程内精确打开 FD 计数向 `SupervisorService` 租借/归还 `connectedDevice` FGS。
- **`gobind` 原生线性边界**：`runtime/sentry/go/pkg/hosted/proxy/usb_host.go` 单源定义 `//gobind:record`（`USBDeviceSnapshot`/`USBConfig`/`USBInterface`/`USBEndpoint`/`USBOpenResult`）与 `USBHost` 接口（`OpenUSBDevice` 双向可取消 `suspend` 回调、`ReleaseUSBLease` 同步回调）。初始设备列表随 `Boot` 传入，热插拔事件经 `Sentry.USBDeviceAttached`/`USBDeviceDetached` 异步推送，零 Protobuf / D-Bus / Rust 中转开销。
- **Sentry Go `extensions/usb`（唯一注册表与零中转数据面）**：`Hub` 统一承担 `(busNum, devNum, portNum)` 确定性槽位分配、USB 2.0/3.0 二进制描述符合成与硬件 `rawDescriptors` 解析、`USBDEVFS_GET_SPEED` 探测，以及动态 devtmpfs / sysfs / `/run/udev` / uevent 维护；接收内核 `usbdevfs` FD 后在进程内直调 `USBDEVFS_*` ioctl，并通过 `fdnotifier` epoll 与进程外 `mmap` 的 off-heap URB 缓冲池承载异步 `SUBMITURB` / `DISCARDURB` / `REAPURB` 与可中断同步 `CONTROL`/`BULK`。

```mermaid
flowchart LR
    subgraph Guest["容器进程（libusb / lsusb / adb / OpenOCD）"]
        App["/dev/bus/usb/BBB/DDD (189:*)<br/>/sys/bus/usb/devices/* · /run/udev · uevent"]
    end
    subgraph SentryProc["Sentry Employee 进程（base.apk · 同进程零 IPC）"]
        subgraph Go["libasl.sentry.so（Go）"]
            Hub["extensions/usb.Hub<br/>唯一设备表 · 槽位分配 · 描述符合成/解析<br/>动态 devtmpfs / sysfs / udev / uevent"]
            Data["usbdevFD<br/>直调内核 USBDEVFS_* ioctl · fdnotifier epoll<br/>off-heap mmap URB 池（64 MiB/FD）"]
        end
        subgraph Kt["SentryService（Kotlin · 仅 dev.asl.usb=true 懒启）"]
            Session["UsbHostSession<br/>UsbDeviceMonitor · UsbPermissionCoordinator<br/>ParcelFileDescriptor.fromFd · connectedDevice FGS"]
        end
    end
    SDK["Android 公开 UsbManager API<br/>requestPermission · openDevice · getFileDescriptor()"]
    Kernel["Android Linux 内核 usbdevfs"]

    App -->|open / read / ioctl / poll| Data
    App -->|sysfs / udev / netlink| Hub
    Session -->|"gobind 强类型 List&lt;USBDeviceSnapshot&gt; / 热插拔推送"| Hub
    Data <-->|"gobind suspend OpenUSBDevice / sync ReleaseUSBLease"| Session
    Data -.->|"in-process SYS_IOCTL + epoll"| Kernel
    Session <--> SDK
    SDK -.-> Kernel
```

## OCI 注解与启用方式

| 注解 | 允许值 | 行为 |
| --- | --- | --- |
| `dev.asl.usb` | `"true"` / `"false"`（缺省关闭） | 为独立根容器启用进程内 `UsbHostSession` 与动态 `/dev/bus/usb`、`/sys/devices/platform/asl-usb`、`/sys/bus/usb/devices/*`、`/sys/dev/char/189:*`、`/run/udev` 与 uevent 热插拔（`base` 内置，无需可选 Split）。未知值报错，不支持在共享网络子容器上单独声明（子容器自动随根沙箱共享已启用的 USB 节点） |

```sh
# 通过 Docker CLI 启用容器 USB 原始设备直通
docker --context asl run -it --rm \
  --label dev.asl.usb=true \
  ubuntu:24.04 bash
```

启用 `dev.asl.usb=true` 的容器调用 `checkpoint` 或 `restore` 时，Sentry 在检查阶段直接拒绝并返回错误——实时内核 `usbdevfs` FD 与在途 URB 不可跨快照迁移。

## 协议映射、ioctl 与能力边界

| 能力域 | Guest Linux 接口 | 宿主 / Sentry 实现与边界 |
| --- | --- | --- |
| **零弹窗列举** | `open("/dev/bus/usb/BBB/DDD", O_RDONLY)`、`read`/`pread`/`lseek`、`/sys/bus/usb/devices/*`、`/run/udev/data/c189:*` | 由 `UsbManager.getDeviceList()` + Go 侧合成/缓存描述符直接服务，不触发 Android 权限弹窗；每条活跃总线附带只读虚拟 Root Hub（`001`）供 `lsusb -t` / `libusb` 遍历 |
| **首次读写授权** | `open("/dev/bus/usb/BBB/DDD", O_RDWR)` | 经 `gobind` 异步 `OpenUSBDevice(deviceID, true)` 触发 `UsbPermissionCoordinator` 单飞系统弹窗（宿主弹窗 60 s 超时、Sentry 侧 90 s 上限，且客体 `SIGKILL` 经 `Task.Block` + `gobind` 双向取消实时中止等待并安全回收竞态 FD）；拒绝映射为 `EACCES`，设备拔出映射为 `ENODEV`；首次打开成功后自动探测 `USBDEVFS_GET_SPEED` 并回填硬件真实 `rawDescriptors` 与 `serial` 至 sysfs |
| **异步 URB 引擎** | `USBDEVFS_SUBMITURB`、`DISCARDURB`、`REAPURB`、`REAPURBNDELAY`、`poll`/`epoll` | 支持 Bulk、Interrupt、Control 与 Isochronous；使用 off-heap `mmap` 桶化缓冲池隔离 Go GC 指针移动（单 URB ≤ 16 MiB、单 FD 在途 ≤ 64 MiB、ISO ≤ 2048 包）；关闭 FD 时先移除 `fdnotifier` 再 `close(hostFD)` 等内核同步 `usb_kill_urb` 后再 `munmap` 与归还 FGS 计数 |
| **同步传输** | `USBDEVFS_CONTROL`、`USBDEVFS_BULK` | 内部统一降级为可中断异步 URB，避免 `timeout=0` 或阻塞端点卡死容器停止/信号投递 |
| **控制与接口操作** | `CLAIMINTERFACE`、`RELEASEINTERFACE`、`SETINTERFACE`、`SETCONFIGURATION`、`CLEAR_HALT`、`RESETEP`、`RESET`、`GETDRIVER`、`DISCONNECT_CLAIM`、`IOCTL`（限 `DISCONNECT`/`CONNECT`）、`ALLOC_STREAMS`、`FREE_STREAMS`、`DROP_PRIVILEGES`、`CONNECTINFO`、`CONNINFO_EX`、`GET_SPEED`、`GET_CAPABILITIES` | 直接转发至宿主 `usbdevfs` FD；`GET_CAPABILITIES` 显式屏蔽 `USBDEVFS_CAP_MMAP`（`0x20`）与 `USBDEVFS_CAP_SUSPEND`（`0x100`），引导 `libusb` 走标准 `SUBMITURB` 路径 |
| **热插拔通知** | `NETLINK_KOBJECT_UEVENT`（group 1 内核 + group 2 `libudev`） | 插拔时原子更新所有沙箱 `MountNamespace` 的 `/dev/bus/usb/*`、`/dev/char/189:*`、`/run/udev/{data,tags}` 并广播 `add`/`change`/`remove` uevent；基于 `3rdparty/gvisor` 的按条目代际失效 `DynamicDirProvider` 确保兄弟设备插拔不失效存活 dentry |
| **不支持 / 宿主受限项** | `mmap` 零拷贝（`USBDEVFS_CAP_MMAP`）、`DISCSIGNAL`、`FORBID/ALLOW_SUSPEND`、`WAIT_FOR_RESUME`、内核已占用设备的驱动解绑 | `mmap` 返回 `ENODEV`，异步信号/挂起 ioctl 返回 `EOPNOTSUPP`；对被 Android 内核驱动占用的接口（如部分 USB 音频/存储），`USBDEVFS_DISCONNECT` 是否允许取决于 OEM SELinux 策略，拒绝时原样透传 `EACCES`/`EBUSY` |

## 权限、FGS 与生命周期

- **无常驻危险权限**：USB 直通不新增运行时 `Manifest.permission`，仅在 `runtime/sentry/kotlin/src/main/AndroidManifest.xml` 声明 `<uses-feature android:name="android.hardware.usb.host" android:required="false" />` 与 `FOREGROUND_SERVICE_CONNECTED_DEVICE`（自动随 `base` 合并），并在 `runtime/sentry/kotlin/BUILD.bazel` 通过 `service_fgs_types` 向 `SupervisorService` 贡献 `connectedDevice`。
- **精确 level-triggered `connectedDevice` 前台服务租约**：`UsbHostSession` 按进程内实际打开的 `usbdevfs` FD 原子计数（`activeOpenFds`）驱动 `EmployeeService.acquireForegroundService(FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)`（`0 -> >0` 租借、`>0 -> 0` 归还），多个容器并发由 `SupervisorFgsController` 原子合并位掩码，Supervisor 重启认养（`onHostAttached`）时框架自动重放活跃租约且不重建 `UsbHostSession`。
- **两阶段优雅关闭**：`SentryService.onClose()` 在 `runtime?.stop()` 之前先调用 `usbSession.beginShutdown()` 立即停止广播监听并解除在途 60 s 授权弹窗等待，避免关停卡死；`finally`（以及 `waitDone()` 与 `bootSentry().onFailure`）调用 `usbSession.close()` 归还 FGS 租约并取消内部协程作用域。

## 模块与契约索引

| 位置 | 职责 |
| --- | --- |
| `3rdparty/gvisor/pkg/sentry/fsimpl/sys/{custom,sys}.go` | 树内通用 `DynamicDirProvider`（`EntryValid`/`Lookup`/`List`）与 `CustomSysfs.DevCharProvider`，支持按条目代际失效的实时 sysfs 目录与 `/sys/dev/char` 合并 |
| `runtime/sentry/go/pkg/hosted/proxy/usb_host.go` | `gobind` 单源 USB 记录类型（`USBDeviceSnapshot`/`USBConfig`/`USBInterface`/`USBEndpoint`/`USBOpenResult`）与 `USBHost` 回调接口 |
| `runtime/sentry/go/pkg/roles/sentry/usb_android_arm64.go` | `Sentry` 启动期设备缓冲、确定性排序交接、热插拔推送入口与 `sentryUSBHost` 适配 |
| `runtime/sentry/go/pkg/sentry/extensions/usb/` | Sentry USB 扩展：`Hub` 唯一注册表与槽位分配、`descriptors.go` 合成/解析、动态 `/dev/bus/usb`、sysfs/udev/uevent、`usbdevFD`、`USBDEVFS_*` ioctl 与 off-heap URB 缓冲池 |
| `runtime/sentry/kotlin/src/main/kotlin/com/github/asl/sys/sentry/usb/` | 进程内 Android SDK 宿主：`UsbHostSession`、`UsbDeviceMonitor`、`UsbPermissionCoordinator`（进程+实例隔离广播 Action）与 `UsbDeviceMapper` |
