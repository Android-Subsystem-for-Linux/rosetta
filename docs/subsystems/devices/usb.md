# USB 原始设备直通（USB Passthrough）

[文档目录](../../README.md) · [内核能力与虚拟设备](../kernel/capabilities.md) · [原生绑定与 gobind](../ipc/native-bindings.md) · [服务、进程树与管理链](../process/architecture.md) · [运行指南](../../guide/running.md)

> 对应代码：`runtime/sentry/kotlin/src/main/kotlin/com/github/asl/sys/sentry/usb/` · `runtime/sentry/go/pkg/hosted/proxy/usb_host.go` · `runtime/sentry/go/pkg/roles/sentry/usb_android_arm64.go` · `runtime/sentry/go/pkg/sentry/extensions/usb/`

**ASL 为开启 `dev.asl.usb=true` 的容器提供 USB 原始设备直通能力，直接内置于 `base.apk` 并与 `SentryService` 同进程运行。** 它基于公开的 Android `UsbManager` 与内核 `usbdevfs` FD 实现，无需 root、Shizuku 或 `@hide` 反射，也不需要额外的 Split APK 或独立进程。容器内会动态暴露 `/dev/bus/usb/{BBB}/{DDD}`（`189:*`）、完整 sysfs、`/run/udev` 与 `NETLINK_KOBJECT_UEVENT` 热插拔广播；未修改的 `libusb` 生态（`lsusb`、`adb`、`fastboot`、`OpenOCD`、`ST-Link`、`dfu-util`、`RTL-SDR`、`gphoto2`、`pcscd`/`ccid` 等）均可开箱使用，未开启该标签的容器则零监听、零节点开销。

## 整体架构

容器内程序访问 `/dev/bus/usb/*` 时，USB 数据传输由 Sentry 进程内的 Go 代码直接调用 Android 内核 `usbdevfs` ioctl，不经过跨进程转发；设备插拔监听与系统授权弹窗则由同进程的 Kotlin `UsbHostSession` 通过 `gobind` 协作完成。

```mermaid
flowchart LR
    subgraph Guest["容器进程（libusb / lsusb / adb / OpenOCD）"]
        App["/dev/bus/usb/BBB/DDD（189:*）· /sys/bus/usb/devices/* · uevent"]
    end
    subgraph SentryProc["Sentry Employee 进程（base.apk · 同进程零 IPC）"]
        subgraph Go["libasl.sentry.so（Go）"]
            Hub["extensions/usb.Hub（唯一设备表 · 描述符合成 · 动态 sysfs/udev）"]
            Data["usbdevFD（直调内核 USBDEVFS_* ioctl · fdnotifier · off-heap URB 池）"]
        end
        subgraph Kt["SentryService（Kotlin · 仅 dev.asl.usb=true 懒启）"]
            Session["UsbHostSession（Monitor · PermissionCoordinator · connectedDevice FGS）"]
        end
    end
    SDK["Android 公开 UsbManager API（requestPermission / openDevice / FD）"]
    Kernel["Android Linux 内核 usbdevfs"]

    App -->|"open / read / ioctl / poll"| Data
    App -->|"sysfs / udev / netlink"| Hub
    Session -->|"gobind USBDeviceSnapshot / 热插拔推送"| Hub
    Data <-->|"gobind suspend OpenUSBDevice / sync ReleaseUSBLease"| Session
    Data -.->|"in-process SYS_IOCTL + epoll"| Kernel
    Session <--> SDK
    SDK -.-> Kernel
```

- **同进程 `gobind` 单跳控制面**：`runtime/sentry/go/pkg/hosted/proxy/usb_host.go` 单源定义 `//gobind:record`（`USBDeviceSnapshot` 等）与 `USBHost` 接口（包含双向可取消的 `suspend` 回调 `OpenUSBDevice` 以及同步回调 `ReleaseUSBLease`）。启动时随 `Boot` 传入初始设备快照，运行期异步推送热插拔事件，全程无需 Protobuf、D-Bus 或 Rust 中转（绑定规范见[原生绑定边界](../ipc/native-bindings.md)）。
- **宿主侧控制面（Kotlin `UsbHostSession`）**：仅当独立根容器声明 `dev.asl.usb=true` 时才按需创建，由三部分组成：
  - **零丢失监听（`UsbDeviceMonitor`）**：先注册系统插拔广播，再读取 `UsbManager.getDeviceList()`，借助有序 `Channel` 同步状态，避免启动窗口漏掉设备事件。
  - **授权弹窗协调（`UsbPermissionCoordinator`）**：按 `deviceId` 做单飞去重与串行排队，支持设备拔出时立即唤醒等待方、拒绝抑制与超时退避；广播 Action 绑定进程 PID 和实例序号，防止多个 `sentry` 进程互相误收。
  - **FD 交接**：打开设备后，用 `ParcelFileDescriptor.fromFd(conn.fileDescriptor)`（内部使用 `F_DUPFD_CLOEXEC`）复制内核 FD，并立刻关闭 `UsbDeviceConnection`。
- **Sentry 侧唯一设备表与零中转数据面（Go `extensions/usb`）**：`Hub` 统一管理 `(busNum, devNum, portNum)` 确定性槽位分配、USB 2.0/3.0 描述符合成与解析、`USBDEVFS_GET_SPEED` 探测，以及动态 devtmpfs / sysfs / `/run/udev` / uevent；`usbdevFD` 在同进程内直调真实内核 `USBDEVFS_*` ioctl，并以 off-heap `mmap` URB 池承载异步传输。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[能力标签字典](../../guide/labels.md)，动态 FGS 清单聚合与重放机制见[服务、进程树与管理链](../process/architecture.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.usb="true"`（传入未知值报错，默认关闭） |
| **容器内接口** | `/dev/bus/usb/{BBB}/{DDD}`（`189:*`，每条活跃总线附带只读虚拟 Root Hub `001`）、`/sys/devices/platform/asl-usb`、`/sys/bus/usb/devices/*`、`/sys/dev/char/189:*`、`/run/udev/{data,tags}` 以及双组 `NETLINK_KOBJECT_UEVENT` |
| **宿主机进程与分包** | 内置于 `base.apk`，与 `SentryService` 同进程运行（无独立 Split APK，无第三方 `.so`） |
| **权限与 FGS** | 无常驻危险权限；清单声明 `android.hardware.usb.host`（`required="false"`）与 `FOREGROUND_SERVICE_CONNECTED_DEVICE`，按进程内 `activeOpenFds` 精确驱动 `connectedDevice` FGS 租约。容器首次以 `O_RDWR` 打开某设备时，会按设备弹出 Android 系统 `UsbManager` 授权框 |
| **多容器与 Checkpoint** | 共享网络子容器不能单独开启或关闭 `dev.asl.usb`（只要根沙箱开启了 USB 直通，子容器就会自动共享已启用的 USB 节点）；启用 `dev.asl.usb=true` 的容器不支持 Checkpoint / Restore，执行时直接拒绝（见 `boot/devices.go`） |

## 核心机制与不变量

### 协议映射、异步 URB 引擎与宿主页对齐

容器仅查看设备列表时不会弹出 Android 权限框；只有以读写方式打开设备时才触发授权，之后所有同步和异步传输都由可中断的异步 URB 引擎直接驱动内核完成：

| 能力域 | Guest Linux 接口 | 宿主 / Sentry 实现与约束 |
| --- | --- | --- |
| **零弹窗列举** | `open(O_RDONLY)`、`read`/`pread`/`lseek`、`/sys/bus/usb/devices/*`、`/run/udev/data/c189:*` | 由 `UsbManager.getDeviceList()` 配合 Go 侧合成与缓存的描述符直接应答，不触发权限弹窗；同时提供只读虚拟 Root Hub（`001`）供 `lsusb -t` 与 `libusb` 遍历 |
| **首次读写授权** | `open("/dev/bus/usb/BBB/DDD", O_RDWR)` | 通过 `gobind` 异步调用 `OpenUSBDevice(deviceID, true)` 做单飞授权（弹窗 60 s 超时，Sentry 上限 90 s；容器收到 `SIGKILL` 时经 `Task.Block` 与 `gobind` 双向取消并回收竞态 FD）。拒绝返回 `EACCES`，拔出返回 `ENODEV`；授权成功后立即探测 `GET_SPEED` 并回填硬件 `rawDescriptors` 与 `serial` |
| **异步 URB 引擎** | `SUBMITURB`、`DISCARDURB`、`REAPURB`、`REAPURBNDELAY`、`poll`/`epoll` | 支持 Bulk、Interrupt、Control 与 Isochronous 四类传输。使用 off-heap `mmap` 桶化池隔离 Go GC（单 URB ≤ 16 MiB、单 FD 在途 ≤ 64 MiB、ISO ≤ 2048 包）。关闭 FD 时先卸载 `fdnotifier`，再 `close(hostFD)` 等待内核 `usb_kill_urb` 完成，最后才 `munmap` 并扣减 FGS 计数 |
| **同步传输** | `USBDEVFS_CONTROL`、`USBDEVFS_BULK` | 内部统一转为可中断的异步 URB，避免 `timeout=0` 或端点阻塞导致容器无法停止或漏收信号 |
| **控制与接口 ioctl** | `CLAIMINTERFACE`、`RELEASEINTERFACE`、`SETINTERFACE`、`SETCONFIGURATION`、`CLEAR_HALT`、`RESETEP`、`RESET`、`GETDRIVER`、`DISCONNECT_CLAIM`、`IOCTL`（限 `DISCONNECT`/`CONNECT`）、`ALLOC/FREE_STREAMS`、`DROP_PRIVILEGES`、`CONNECTINFO(_EX)`、`GET_SPEED`、`GET_CAPABILITIES` | 直接转发给内核 `usbdevfs` FD。其中 `GET_CAPABILITIES` 显式屏蔽 `USBDEVFS_CAP_MMAP`（`0x20`）与 `USBDEVFS_CAP_SUSPEND`（`0x100`），引导 `libusb` 走标准 `SUBMITURB` |
| **热插拔通知** | `NETLINK_KOBJECT_UEVENT`（组 1 内核 + 组 2 `libudev`） | 插拔时原子更新沙箱内所有 `MountNamespace` 的 `/dev/bus/usb/*`、`/sys/dev/char/189:*` 与 `/run/udev/{data,tags}`，并广播 `add`/`change`/`remove`。依托 `3rdparty/gvisor` 的 `DynamicDirProvider` 按条目代际失效，兄弟设备插拔不会让存活设备的 dentry 失效 |

- **宿主页对齐不变量**：`extensions/usb/urb_pool.go` 按 `hostarch.HostPageSize` 对齐所有 off-heap `mmap` URB 块，最小桶取 `urbSmallBucket = max(4 KiB, HostPageSize)`（在 16 KiB 页内核下自动提升到 16 KiB），详见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)。

### FGS 租约与两阶段优雅关闭

为了既保证 USB 设备传输期间不被系统后台查杀，又避免停止容器时卡死在未关闭的授权弹窗上，`UsbHostSession` 采用精确计数的 FGS 租约和两阶段关停流程：

- **精确 level-triggered `connectedDevice` 租约**：`UsbHostSession` 根据进程内实际打开的 `usbdevfs` FD 原子计数 `activeOpenFds` 来控制 `acquireForegroundService(FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)`（计数 `0 → >0` 时申请租约，`>0 → 0` 时归还）。多容器并发由 `SupervisorFgsController` 合并位掩码；Supervisor 重启认养（`onHostAttached`）时自动重放活跃租约，无需重建 `UsbHostSession`。
- **两阶段关闭**：`SentryService.onClose()` 在执行 `runtime?.stop()` 之前，先调用 `usbSession.beginShutdown()` 停止广播监听并立刻唤醒正在等待的 60 s 授权弹窗，防止停机卡死；随后在 `finally`（以及 `waitDone()` 和启动失败路径）中调用 `usbSession.close()` 归还 FGS 租约并取消协程作用域。

### 模块与契约索引

| 位置 | 职责 |
| --- | --- |
| `3rdparty/gvisor/pkg/sentry/fsimpl/sys/{custom,sys}.go` | 通用 `DynamicDirProvider` 与 `CustomSysfs.DevCharProvider`，支持按条目代际失效的实时 sysfs 与 `/sys/dev/char` 合并 |
| `runtime/sentry/go/pkg/hosted/proxy/usb_host.go` | `gobind` 单源 USB 记录类型与 `USBHost` 回调接口 |
| `runtime/sentry/go/pkg/roles/sentry/usb_android_arm64.go` | 启动期设备缓冲、确定性排序交接、热插拔推送与 `sentryUSBHost` 适配 |
| `runtime/sentry/go/pkg/sentry/extensions/usb/` | `Hub` 唯一设备表、`descriptors.go`、动态 devtmpfs/sysfs/udev/uevent、`usbdevFD` 与 off-heap URB 缓冲池 |
| `runtime/sentry/kotlin/src/main/kotlin/com/github/asl/sys/sentry/usb/` | `UsbHostSession`、`UsbDeviceMonitor`、`UsbPermissionCoordinator` 与 `UsbDeviceMapper` |

## 能力边界与快速示例

- **不支持 / 宿主受限项**：
  - `mmap` 零拷贝（`USBDEVFS_CAP_MMAP`）不支持，调用返回 `ENODEV`。
  - `DISCSIGNAL`、`FORBID/ALLOW_SUSPEND` 与 `WAIT_FOR_RESUME` 返回 `EOPNOTSUPP`。
  - 如果设备接口已被 Android 内核驱动占用（例如部分 USB 音频或存储设备），调用 `USBDEVFS_DISCONNECT` 会受 OEM SELinux 策略限制，被拒时原样返回 `EACCES` 或 `EBUSY`。

```sh
# 通过主机 Docker CLI 启用容器 USB 原始设备直通
docker --context asl run -it --rm --label dev.asl.usb=true ubuntu:24.04 bash
```
