# 虚拟蓝牙（Bluetooth）

[文档目录](../../README.md) · [内核能力与虚拟设备](../kernel/capabilities.md) · [P2P D-Bus 契约](../ipc/native-bindings.md) · [服务、进程树与管理链](../process/architecture.md) · [第三方依赖](../../development/third-party.md)

> 对应代码：`runtime/bluetooth/` · `bindings/bluez/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/bluetooth/`

**ASL 为开启 `dev.asl.bluetooth=true` 的容器提供基于公开 Android SDK API 实现的蓝牙虚拟化（归属可选 `split_bluetooth` 分包，无需 root、无需 Shizuku，也不用 `@hide` 反射）。** 容器内会看到标准的 `/sys/class/bluetooth/hci0` 与 Linux `AF_BLUETOOTH` 套接字（覆盖 `BTPROTO_HCI` MGMT 1.19、`BTPROTO_L2CAP` 与 `BTPROTO_RFCOMM`）。未修改的 BlueZ、Bleak、SimpleBLE、btleplug 以及 Python `socket(AF_BLUETOOTH)` 可直接完成扫描、BLE GATT、RFCOMM、L2CAP CoC 与 BLE 外设广播；未开启该标签时，调用 `socket(AF_BLUETOOTH)` 会原样返回 `EAFNOSUPPORT`。

## 整体架构

容器内的蓝牙程序照常操作 `/sys/class/bluetooth/hci0` 和 `AF_BLUETOOTH` 套接字；Sentry 只做轻量转发，所有协议解析、GATT 状态机和扫描调度都在宿主全局单例 `BluetoothService` 内完成，再映射到 Android 公开蓝牙 SDK。

```mermaid
flowchart LR
    subgraph Guest["容器进程（BlueZ / Bleak / PyBluez）"]
        App["bluetoothd · bluetoothctl · Bleak（AF_BLUETOOTH + hci0）"]
    end
    subgraph Sentry["Sentry Employee（Go 薄转发壳）"]
        VFS["/sys/class/bluetooth/hci0 + NETLINK_KOBJECT_UEVENT"]
        Proxy["extensions/bluetooth（P2P D-Bus · 薄转发 · EnsureSingleton 自愈）"]
    end
    subgraph Host["BluetoothService（SharedSingleton · Kotlin + Rust + BlueZ LGPL）"]
        Native["libasl.bluetooth.so（P2P D-Bus dev.asl.Bluetooth1 · MGMT 1.19 · SDP · 流中继）"]
        BlueZ["libbluez_shared.so（BlueZ 5.88 LGPL · ATT / GATT · 单线程 epoll Reactor）"]
        Kt["BluetoothService.HostBridge（ScanArbiter · Nordic BleManager · SocketStreamBridge）"]
    end
    SDK["Android 公开 Bluetooth SDK（Scanner / Gatt / Advertiser / Socket）"]

    App -->|"socket / ioctl / read / write"| Proxy
    App -->|"sysfs / udev"| VFS
    Proxy <-->|"P2P D-Bus + SCM_RIGHTS SOCK_SEQPACKET"| Native
    Native <-->|"bindgen FFI"| BlueZ
    Native <-->|"UniFFI 0.33 async BluetoothHost"| Kt
    Kt <--> SDK
```

- **宿主协议引擎（`BluetoothService`）**：以按需共享单例运行，监听 `{dataDir}/run/bluetooth/bt.sock`（P2P D-Bus `dev.asl.Bluetooth1`，传输规范见[P2P D-Bus 契约](../ipc/native-bindings.md)）。全部协议转换都在宿主侧完成，包括 MGMT 1.19、基于 BlueZ 5.88 LGPL-2.1+ 的 ATT/GATT Server 与 Client、只读 SDP 应答器、BLE AD 广播解析，以及多容器会话与数据流多路复用。
- **Sentry 侧的薄转发层（Go）**：`extensions/bluetooth` 只维护 `/sys/class/bluetooth/hci0` 的 sysfs/uevent 和协议无关的转发通道；数据面通过 `SCM_RIGHTS` 传递 `AF_UNIX SOCK_SEQPACKET` FD，直连宿主的 BlueZ Reactor 与流中继。树内 `3rdparty/gvisor/pkg/abi/linux/socket.go` 仅保留最小的通用接缝 `RawSockAddr`。
- **按需自愈**：`BluetoothService` 空闲 60 s 后自动退出；若后续建链遇到 `ENOENT` 或 `ECONNREFUSED`，Sentry 会调用 `EnsureSingleton("bluetooth")` 自动唤醒并恢复连接。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[能力标签字典](../../guide/labels.md)，`SharedSingleton` 生命周期机制见[服务、进程树与管理链](../process/architecture.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签与注解** | 用户标签 `dev.asl.bluetooth="true"`（传入未知值直接报错）；内部注解 `dev.asl.bluetooth.socket` 由 `EngineService` 自动注入为 `{dataDir}/run/bluetooth/bt.sock` |
| **容器内接口** | 暴露 `/sys/class/bluetooth/hci0`（并投递 `add` uevent）与 `AF_BLUETOOTH`（`BTPROTO_HCI`、`BTPROTO_L2CAP`、`BTPROTO_RFCOMM`）；未开启蓝牙时 `socket(AF_BLUETOOTH)` 返回 `EAFNOSUPPORT` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("bluetooth")`、`idleTimeout = 60s`、`retainSelf = true`），归属可选 `split_bluetooth` 分包；缺少分包时抛出 `FeatureNotInstalledException` |
| **权限模型** | Android 12+（API 31+）仅声明 `BLUETOOTH_SCAN`（带 `neverForLocation`）、`BLUETOOTH_CONNECT` 与 `BLUETOOTH_ADVERTISE`，不索取位置权限；API 29–30 的旧蓝牙权限与 `ACCESS_FINE_LOCATION` 限定 `maxSdkVersion="30"`。`BluetoothRuntimePermission` 获授后会通过 `onGranted` 回调 `BluetoothControl.refreshAdapter()`，立刻将最新适配器状态同步给活跃容器 |
| **多容器与 Checkpoint** | 共享网络子容器不能单独开启蓝牙；启用 `dev.asl.bluetooth=true` 的容器不支持 Checkpoint / Restore，执行时直接返回 `EOPNOTSUPP`（见 `boot/devices.go`） |

## 核心机制与不变量

### 协议语义映射与 ATT / MGMT 不变量

Android 公开 SDK 既不开放原始 HCI 数据帧，也不允许随意绑定经典蓝牙的 L2CAP PSM。因此，ASL 在 `libasl.bluetooth.so` 与 Android SDK 之间按业务语义分层映射，让容器内常见的蓝牙库无需修改即可工作：

| 能力域 | Guest Linux 接口 | 宿主实现与 Android API | 支持状态与约束 |
| --- | --- | --- | --- |
| **适配器发现与控制** | `/sys/class/bluetooth/hci0`、HCI ioctl、`HCI_CHANNEL_CONTROL`（MGMT 1.19） | `mgmt` + `AdapterMonitor`（`BluetoothAdapter` / `BluetoothManager`） | 支持枚举、查询通电状态、同步已配对设备与 `PairDevice`（`createBond()`）。无法静默开关系统蓝牙或修改永久设备名；蓝牙关闭或无权限时 `SetPowered` 返回 `RFKILLED` 或 `PERMISSION_DENIED` |
| **BLE / 经典扫描** | MGMT `StartDiscovery`/`StopDiscovery`、`DeviceFound`/`Discovering` | `ScanArbiter`（`BluetoothLeScanner` + `startDiscovery()`） | 合并多个容器的扫描租约，并强制守卫 Android 的 30 s 最多启动 5 次扫描限频；新接入容器会立刻收到 15 s 内的缓存设备回放 |
| **BLE GATT Client** | `BTPROTO_L2CAP` `CID=4`（ATT） | `libbluez_shared.so`（`bt_att`/`gatt_db`/`bt_gatt_server`）+ Nordic `BleManager`（`2.11.0`） | 支持 MTU 协商（连接后自动请求 517 B）、服务/特征/描述符发现、`ReadBlob`、带响应与不带响应写、Prepared/Execute Write 以及 CCCD 订阅 |
| **BLE GATT Server 与广播** | MGMT `*Advertising`、`BTPROTO_L2CAP` `CID=4` 被动监听 | `ble_ad` + `libbluez_shared.so`（`bt_gatt_client`）+ `BleAdvertisingManager`/`GattPeripheralManager` | 结构化解析 BLE AD 广播；本地监听 `CID=4` 后探测服务表并同步至 `BluetoothGattServer`，双向转发读写与 Notify/Indicate，自动过滤系统托管的 GAP `0x1800` 与 GATT `0x1801` |
| **经典蓝牙 SDP** | `BTPROTO_L2CAP` `PSM=1`（SDP） | `sdp` + `BluetoothDevice.getUuids()`/`fetchUuidsWithSdp()` | 最小只读 SDP 应答器，实时合成 `ServiceSearchAttributeResponse`，支持分页与 SPP 等标准 Profile |
| **经典蓝牙 RFCOMM** | `BTPROTO_RFCOMM` `connect`/`bind`/`listen`/`accept` | `SocketStreamBridge` + UniFFI `NativeStreamHandle` | 未指定 UUID 时默认映射到标准 SPP UUID；原生 FD 生命周期始终留在 Rust 侧，不越界交给 Kotlin |
| **BLE L2CAP CoC** | `BTPROTO_L2CAP` `SOCK_SEQPACKET`/`SOCK_STREAM` 动态 PSM（`>= 0x0080`） | `SocketStreamBridge`（`create/listenUsing*L2capChannel`，API 29+） | 支持客户端主动发起连接与服务端动态 PSM 监听，调用 `getsockname` 可获取 Android 分配的实际 PSM |

- **ATT 流水线与 MGMT 兼容边界**：在 GATT Client 侧，宿主 GATT 操作由 Nordic `BleManager` 串行队列执行，`WriteCommand` 支持有界流水线并在读写操作前插入 FIFO 栅栏。由于公开 SDK 不开放底层控制器开关和密钥表写入，MGMT 的 `SET_DISCOVERABLE`..`SET_ADVERTISING` 仅回传当前 `settings` 位图，`LOAD_LINK_KEYS`..`SET_BLOCKED_KEYS` 则返回空成功以兼容 `bluetoothd` 启动流程。
- **GATT Peripheral 单容器独占隔离**：容器本地监听 `CID=4` 后，Rust 侧通过 `Incoming` D-Bus 信号与 `SOCK_SEQPACKET` FD 探测本地服务表并同步到宿主。`GattPeripheralManager` 强制同一时间只允许一个容器独占 GATT Server 属主；如果第二个容器也尝试注册，宿主会明确报错，不会覆盖已有服务。

### 会话生命周期、队列隔离与许可边界

多容器共享同一蓝牙服务时，连接清理、扫描防洪峰和开源许可合规由三条固定机制保障：

- **会话锚点与双队列隔离**：每个容器都会与 `bt.sock` 建立一条 P2P D-Bus 连接（`dev.asl.Bluetooth1`，路径 `/dev/asl/Bluetooth`）作为生命周期锚点。MGMT 通道内部将事件拆成两条队列：关键的控制与连接事件使用 512 槽优先出队，扫描结果使用 128 槽并按 `DROP_OLDEST` 丢弃旧包，防止 BLE 扫描风暴挤丢关键事件。
- **断连自动回收与 60 s 空闲退出**：一旦容器断连（`conn.closed().await`），Rust 侧立即关闭关联的 BlueZ Reactor 句柄、监听套接字与流中继，并回调 `BluetoothHost.releaseSession` 释放扫描租约、GATT 连接、广播集以及 GATT Server 属主。当全部会话归零满 60 s 时，服务自动退出并调用 `NativeBluetoothSession.shutdown()` 断开回调环。
- **BlueZ 5.88 零 GPL-2.0+ 隔离**：`libbluez_shared.so` 只编译上游 BlueZ 5.88 中明确标注 `LGPL-2.1-or-later` 的 7 份共享源码，搭配自研 epoll/timerfd Reactor 并动态链接 `libc++_shared.so`。整套构建由 `//bindings/bluez:bluez_license_audit_test` 的 SPDX 与 `#include` 白名单门禁守护（许可文件清单见[第三方依赖](../../development/third-party.md)）。

### 模块与契约索引

| 位置 | 职责 |
| --- | --- |
| `bindings/bluez/` | BlueZ 5.88 LGPL-2.1+ 独立 16 KiB `.so`（`libbluez_shared.so`）、自研 epoll/timerfd Reactor 与许可审计门禁 |
| `contracts/dbus/`、`framework/dbus/` | `dev.asl.Bluetooth1` P2P D-Bus 单源契约与服务端底座 |
| `runtime/sentry/go/pkg/sentry/extensions/bluetooth/` | Sentry 薄转发层：`AF_BLUETOOTH`、P2P D-Bus + `SCM_RIGHTS` 客户端、`EnsureSingleton` 自愈与 sysfs/uevent |
| `runtime/bluetooth/{rust,kotlin}/` | `libasl.bluetooth.so`（MGMT/SDP/BLE AD/流中继）与 `BluetoothService`（`AdapterMonitor`/`ScanArbiter`/`GattClientManager`/`BleAdvertisingManager`/`GattPeripheralManager`/`SocketStreamBridge`） |

## 能力边界与快速示例

- **不支持的接口**：`HCI_CHANNEL_RAW`、`HCI_CHANNEL_USER`、A2DP/HFP 音频协议、经典 HID/PAN 以及固定 Classic L2CAP PSM 一律返回 `EOPNOTSUPP` 或 MGMT `NOT_SUPPORTED`。其中蓝牙音频直接走 [AudioService](../media/audio.md)，外接蓝牙键鼠与手柄则通过 Android 系统与 [GraphicsService](../graphics/input-and-external.md) 的虚拟 `evdev` 透传进容器。

```sh
# 通过主机 Docker CLI 启用容器虚拟蓝牙
docker --context asl run -it --rm --label dev.asl.bluetooth=true ubuntu:24.04 bash
```
