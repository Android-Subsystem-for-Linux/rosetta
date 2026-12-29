# USB 原始设备直通（USB Passthrough）

[文档目录](../../README.md) · [内核能力与虚拟设备](../kernel/capabilities.md) · [原生绑定与 gobind](../ipc/native-bindings.md) · [服务、进程树与管理链](../process/architecture.md) · [运行指南](../../guide/running.md)

> 对应代码：`runtime/sentry/kotlin/src/main/kotlin/com/github/asl/sys/sentry/usb/` · `runtime/sentry/go/pkg/hosted/proxy/usb_host.go` · `runtime/sentry/go/pkg/roles/sentry/usb_android_arm64.go` · `runtime/sentry/go/pkg/sentry/extensions/usb/`

**ASL 为开启 `dev.asl.usb=true` 的容器提供内置于 `base` 与 `SentryService` 同进程的 USB 原始设备直通（基于公开 Android `UsbManager` 与内核 `usbdevfs` FD，零 root、零 Shizuku、零 `@hide` 反射、无需额外 Split APK 或独立进程）。** 容器内动态暴露 `/dev/bus/usb/{BBB}/{DDD}`（`189:*`）、完整 sysfs、`/run/udev` 与 `NETLINK_KOBJECT_UEVENT` 热插拔广播，使未修改的 `libusb` 生态（`lsusb`、`adb`、`fastboot`、`OpenOCD`、`ST-Link`、`dfu-util`、`RTL-SDR`、`gphoto2`、`pcscd`/`ccid` 等）开箱运行；未声明该注解的容器零监听、零节点开销。

## 整体架构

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

- **同进程 `gobind` 单跳控制面**：`runtime/sentry/go/pkg/hosted/proxy/usb_host.go` 单源定义 `//gobind:record`（`USBDeviceSnapshot` 等）与 `USBHost` 接口（`OpenUSBDevice` 双向可取消 `suspend` 回调、`ReleaseUSBLease` 同步回调），初始快照随 `Boot` 传入、热插拔事件异步推送，零 Protobuf / D-Bus / Rust 中转（绑定规范见[原生绑定边界](../ipc/native-bindings.md)）。
- **Kotlin 控制面（`UsbHostSession`）**：仅在独立根容器声明 `dev.asl.usb=true` 时懒创建。`UsbDeviceMonitor` 先注册插拔广播再读 `UsbManager.getDeviceList()` 借有序 `Channel` 零丢失同步；`UsbPermissionCoordinator` 执行按 `deviceId` 单飞去重、串行排队、拔出即时唤醒、拒绝抑制与超时退避的授权弹窗（广播 Action 绑定进程 PID 与实例序号避免跨 `sentry` 误收）；打开设备时用 `ParcelFileDescriptor.fromFd(conn.fileDescriptor)`（`F_DUPFD_CLOEXEC`）复制内核 FD 后立即关闭 `UsbDeviceConnection`。
- **Go 唯一注册表与零中转数据面（`extensions/usb`）**：`Hub` 统一负责 `(busNum, devNum, portNum)` 确定性槽位分配、USB 2.0/3.0 描述符合成/解析、`USBDEVFS_GET_SPEED` 探测与动态 devtmpfs / sysfs / `/run/udev` / uevent；`usbdevFD` 在进程内直调真实内核 `USBDEVFS_*` ioctl 并以 off-heap `mmap` URB 池承载异步传输。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[运行指南](../../guide/running.md#容器能力开关devasl-标签)，动态 FGS 清单聚合与重放机制见[服务、进程树与管理链](../process/architecture.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.usb="true"`（未知值报错；默认关闭） |
| **容器内接口** | `/dev/bus/usb/{BBB}/{DDD}`（`189:*`，每条活跃总线附只读虚拟 Root Hub `001`）、`/sys/devices/platform/asl-usb`、`/sys/bus/usb/devices/*`、`/sys/dev/char/189:*`、`/run/udev/{data,tags}` 与双组 `NETLINK_KOBJECT_UEVENT` |
| **宿主机进程与分包** | 内置于 `base.apk` 与 `SentryService` 同进程（零独立 Split APK、零第三方 `.so`） |
| **权限与 FGS** | 无常驻危险权限；声明 `android.hardware.usb.host`（`required="false"`）与 `FOREGROUND_SERVICE_CONNECTED_DEVICE`，按进程内 `activeOpenFds` 精确驱动 `connectedDevice` FGS 租约；首次 `O_RDWR` 按设备弹出 Android 系统 `UsbManager` 授权框 |
| **多容器与 Checkpoint** | 不支持在共享网络子容器上单独声明（子容器自动随根沙箱共享已启用的 USB 节点）；启用 `dev.asl.usb=true` 的容器拒绝 Checkpoint / Restore（见 `boot/devices.go`） |

## 核心机制与不变量

### 协议映射、异步 URB 引擎与宿主页对齐

| 能力域 | Guest Linux 接口 | 宿主 / Sentry 实现与约束 |
| --- | --- | --- |
| **零弹窗列举** | `open(O_RDONLY)`、`read`/`pread`/`lseek`、`/sys/bus/usb/devices/*`、`/run/udev/data/c189:*` | 由 `UsbManager.getDeviceList()` + Go 合成/缓存描述符直接服务，不触发权限弹窗；附带只读虚拟 Root Hub（`001`）供 `lsusb -t` / `libusb` 遍历 |
| **首次读写授权** | `open("/dev/bus/usb/BBB/DDD", O_RDWR)` | 经 `gobind` 异步 `OpenUSBDevice(deviceID, true)` 单飞授权（弹窗 60 s 超时、Sentry 90 s 上限；客体 `SIGKILL` 经 `Task.Block` + `gobind` 双向取消中止并回收竞态 FD）；拒绝→`EACCES`，拔出→`ENODEV`；成功后探测 `GET_SPEED` 并回填硬件 `rawDescriptors` 与 `serial` |
| **异步 URB 引擎** | `SUBMITURB`、`DISCARDURB`、`REAPURB`、`REAPURBNDELAY`、`poll`/`epoll` | 支持 Bulk / Interrupt / Control / Isochronous；off-heap `mmap` 桶化池隔离 Go GC（单 URB ≤ 16 MiB、单 FD 在途 ≤ 64 MiB、ISO ≤ 2048 包）；关闭 FD 时先卸 `fdnotifier` 再 `close(hostFD)` 等内核 `usb_kill_urb` 后再 `munmap` 与减 FGS 计数 |
| **同步传输** | `USBDEVFS_CONTROL`、`USBDEVFS_BULK` | 内部统一降级为可中断异步 URB，避免 `timeout=0` 或阻塞端点卡死容器停止与信号投递 |
| **控制与接口 ioctl** | `CLAIMINTERFACE`、`RELEASEINTERFACE`、`SETINTERFACE`、`SETCONFIGURATION`、`CLEAR_HALT`、`RESETEP`、`RESET`、`GETDRIVER`、`DISCONNECT_CLAIM`、`IOCTL`（限 `DISCONNECT`/`CONNECT`）、`ALLOC/FREE_STREAMS`、`DROP_PRIVILEGES`、`CONNECTINFO(_EX)`、`GET_SPEED`、`GET_CAPABILITIES` | 直转内核 `usbdevfs` FD；`GET_CAPABILITIES` 显式屏蔽 `USBDEVFS_CAP_MMAP`（`0x20`）与 `USBDEVFS_CAP_SUSPEND`（`0x100`），引导 `libusb` 走标准 `SUBMITURB` |
| **热插拔通知** | `NETLINK_KOBJECT_UEVENT`（组 1 内核 + 组 2 `libudev`） | 插拔时原子更新全部沙箱 `MountNamespace` 的 `/dev/bus/usb/*`、`/sys/dev/char/189:*`、`/run/udev/{data,tags}` 并广播 `add`/`change`/`remove`；依托 `3rdparty/gvisor` `DynamicDirProvider` 按条目代际失效，兄弟设备插拔不失效存活 dentry |

- **宿主页对齐不变量**：`extensions/usb/urb_pool.go` 按 `hostarch.HostPageSize` 对齐全部 off-heap `mmap` URB 块，最小桶取 `urbSmallBucket = max(4 KiB, HostPageSize)`（16 KiB 内核下自动提升至 16 KiB），详见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)。

### FGS 租约与两阶段优雅关闭

- **精确 level-triggered `connectedDevice` 租约**：`UsbHostSession` 以进程内实际打开的 `usbdevfs` FD 原子计数 `activeOpenFds` 驱动 `acquireForegroundService(FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)`（`0 → >0` 租借、`>0 → 0` 归还）；多容器并发由 `SupervisorFgsController` 合并位掩码，Supervisor 重启认养（`onHostAttached`）自动重放活跃租约且不重建 `UsbHostSession`。
- **两阶段关闭**：`SentryService.onClose()` 在 `runtime?.stop()` 前先调用 `usbSession.beginShutdown()` 停止广播监听并解除在途 60 s 授权等待，避免关停卡死；随后在 `finally`（以及 `waitDone()` 与启动失败路径）调用 `usbSession.close()` 归还 FGS 租约并取消协程作用域。

### 模块与契约索引

| 位置 | 职责 |
| --- | --- |
| `3rdparty/gvisor/pkg/sentry/fsimpl/sys/{custom,sys}.go` | 通用 `DynamicDirProvider` 与 `CustomSysfs.DevCharProvider`，支持按条目代际失效的实时 sysfs 与 `/sys/dev/char` 合并 |
| `runtime/sentry/go/pkg/hosted/proxy/usb_host.go` | `gobind` 单源 USB 记录类型与 `USBHost` 回调接口 |
| `runtime/sentry/go/pkg/roles/sentry/usb_android_arm64.go` | 启动期设备缓冲、确定性排序交接、热插拔推送与 `sentryUSBHost` 适配 |
| `runtime/sentry/go/pkg/sentry/extensions/usb/` | `Hub` 唯一注册表、`descriptors.go`、动态 devtmpfs/sysfs/udev/uevent、`usbdevFD` 与 off-heap URB 缓冲池 |
| `runtime/sentry/kotlin/src/main/kotlin/com/github/asl/sys/sentry/usb/` | `UsbHostSession`、`UsbDeviceMonitor`、`UsbPermissionCoordinator` 与 `UsbDeviceMapper` |

## 能力边界与快速示例

- **不支持 / 宿主受限项**：`mmap` 零拷贝（`USBDEVFS_CAP_MMAP`）返回 `ENODEV`；`DISCSIGNAL`、`FORBID/ALLOW_SUSPEND`、`WAIT_FOR_RESUME` 返回 `EOPNOTSUPP`；对被 Android 内核驱动占用的接口（如部分 USB 音频/存储），`USBDEVFS_DISCONNECT` 受 OEM SELinux 策略约束，拒绝时原样透传 `EACCES`/`EBUSY`。

```sh
# 通过主机 Docker CLI 启用容器 USB 原始设备直通
docker --context asl run -it --rm --label dev.asl.usb=true ubuntu:24.04 bash
```
