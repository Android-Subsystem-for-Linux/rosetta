# 虚拟蓝牙（Bluetooth）

[文档目录](../../README.md) · [内核能力与虚拟设备](../kernel/capabilities.md) · [P2P D-Bus 契约](../ipc/native-bindings.md) · [服务、进程树与管理链](../process/architecture.md) · [第三方依赖](../../development/third-party.md)

> 对应代码：`runtime/bluetooth/` · `bindings/bluez/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/bluetooth/`

**ASL 为开启 `dev.asl.bluetooth=true` 的容器提供基于公开 Android SDK API 的蓝牙虚拟化（归属可选 `split_bluetooth` 分包，零 root、零 Shizuku、零 `@hide` 反射）。** 容器内暴露 `/sys/class/bluetooth/hci0` 与标准 Linux `AF_BLUETOOTH`（`BTPROTO_HCI` MGMT 1.19、`BTPROTO_L2CAP` 与 `BTPROTO_RFCOMM`），支持未修改的 BlueZ、Bleak / SimpleBLE / btleplug 与 Python `socket(AF_BLUETOOTH)` 执行扫描、BLE GATT、RFCOMM、L2CAP CoC 与 BLE 外设广播；未声明该注解的容器按原样返回 `EAFNOSUPPORT`。

## 整体架构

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

- **宿主协议引擎（`BluetoothService`）**：按需共享单例服务，监听 `{dataDir}/run/bluetooth/bt.sock`（P2P D-Bus `dev.asl.Bluetooth1`，传输规范见[P2P D-Bus 契约](../ipc/native-bindings.md)）。在宿主侧完成全部协议转换，包括 MGMT 1.19、基于 BlueZ 5.88 LGPL-2.1+ 的 ATT/GATT Server 与 Client、只读 SDP 应答器、BLE AD 解析以及会话与流多路复用。
- **Sentry Go 薄转发壳**：`extensions/bluetooth` 仅维护 `/sys/class/bluetooth/hci0` sysfs/uevent 与协议无关的转发层；数据面经 `SCM_RIGHTS` 传递 `AF_UNIX SOCK_SEQPACKET` FD 直连 BlueZ 与流中继。树内 `3rdparty/gvisor/pkg/abi/linux/socket.go` 仅保留最小通用接缝 `RawSockAddr`。
- **按需自愈**：`BluetoothService` 空闲 60 s 自动退出，后续建链遇 `ENOENT`/`ECONNREFUSED` 时由 Sentry 经 `EnsureSingleton("bluetooth")` 自动唤醒恢复。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[运行指南](../../guide/running.md#容器能力开关devasl-标签)，`SharedSingleton` 生命周期机制见[服务、进程树与管理链](../process/architecture.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签与注解** | 用户标签 `dev.asl.bluetooth="true"`（未知值报错）；内部注解 `dev.asl.bluetooth.socket` 由 `EngineService` 注入为 `{dataDir}/run/bluetooth/bt.sock` |
| **容器内接口** | `/sys/class/bluetooth/hci0`（投递 `add` uevent）与 `AF_BLUETOOTH`（`BTPROTO_HCI`、`BTPROTO_L2CAP`、`BTPROTO_RFCOMM`）；未开启时 `socket(AF_BLUETOOTH)` 返回 `EAFNOSUPPORT` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("bluetooth")`、`idleTimeout = 60s`、`retainSelf = true`），归属可选 `split_bluetooth` 分包；缺包抛出 `FeatureNotInstalledException` |
| **权限模型** | Android 12+（API 31+）仅声明 `BLUETOOTH_SCAN`（`neverForLocation`）、`BLUETOOTH_CONNECT` 与 `BLUETOOTH_ADVERTISE`，不索取位置权限；API 29–30 旧权限与 `ACCESS_FINE_LOCATION` 限定 `maxSdkVersion="30"`。`BluetoothRuntimePermission` 获授后经 `onGranted` 回调 `BluetoothControl.refreshAdapter()` 立即同步状态至活跃容器 |
| **多容器与 Checkpoint** | 共享网络子容器不支持单独开启；启用 `dev.asl.bluetooth=true` 的容器调用 Checkpoint / Restore 直接返回 `EOPNOTSUPP`（见 `boot/devices.go`） |

## 核心机制与不变量

### 协议语义映射与 ATT / MGMT 不变量

因 Android 公开 SDK 不开放原始 HCI 帧与任意 Classic L2CAP PSM，ASL 在 `libasl.bluetooth.so` 与 Android SDK 间按业务语义分层映射：

| 能力域 | Guest Linux 接口 | 宿主实现与 Android API | 支持状态与约束 |
| --- | --- | --- | --- |
| **适配器发现与控制** | `/sys/class/bluetooth/hci0`、HCI ioctl、`HCI_CHANNEL_CONTROL`（MGMT 1.19） | `mgmt` + `AdapterMonitor`（`BluetoothAdapter` / `BluetoothManager`） | 支持枚举、通电状态、已配对设备同步与 `PairDevice`（`createBond()`）；不能静默开关系统蓝牙或改写永久名，关闭或无权限时 `SetPowered` 返回 `RFKILLED` / `PERMISSION_DENIED` |
| **BLE / 经典扫描** | MGMT `StartDiscovery`/`StopDiscovery`、`DeviceFound`/`Discovering` | `ScanArbiter`（`BluetoothLeScanner` + `startDiscovery()`） | 合并多容器扫描租约并守卫 30 s 最多 5 次启动限频，新容器即时回放 15 s 缓存设备 |
| **BLE GATT Client** | `BTPROTO_L2CAP` `CID=4`（ATT） | `libbluez_shared.so`（`bt_att`/`gatt_db`/`bt_gatt_server`）+ Nordic `BleManager`（`2.11.0`） | 支持 MTU 协商（连接后自动请求 517 B）、服务/特征/描述符发现、`ReadBlob`、带/不带响应写、Prepared/Execute Write 与 CCCD 订阅 |
| **BLE GATT Server 与广播** | MGMT `*Advertising`、`BTPROTO_L2CAP` `CID=4` 被动监听 | `ble_ad` + `libbluez_shared.so`（`bt_gatt_client`）+ `BleAdvertisingManager`/`GattPeripheralManager` | 结构化解析 BLE AD 广播；本地监听 `CID=4` 后探测服务表同步至 `BluetoothGattServer` 并双向转发读写与 Notify/Indicate，自动过滤系统托管 GAP `0x1800` / GATT `0x1801` |
| **经典蓝牙 SDP** | `BTPROTO_L2CAP` `PSM=1`（SDP） | `sdp` + `BluetoothDevice.getUuids()`/`fetchUuidsWithSdp()` | 最小只读 SDP 应答器，实时合成 `ServiceSearchAttributeResponse`（支持分页与 SPP 等标准 Profile） |
| **经典蓝牙 RFCOMM** | `BTPROTO_RFCOMM` `connect`/`bind`/`listen`/`accept` | `SocketStreamBridge` + UniFFI `NativeStreamHandle` | 未指定 UUID 默认映射标准 SPP UUID；原生 FD 生命周期留在 Rust，不越界至 Kotlin |
| **BLE L2CAP CoC** | `BTPROTO_L2CAP` `SOCK_SEQPACKET`/`SOCK_STREAM` 动态 PSM（`>= 0x0080`） | `SocketStreamBridge`（`create/listenUsing*L2capChannel`，API 29+） | 支持客户端发起与服务端动态 PSM 监听，`getsockname` 返回 Android 分配的实际 PSM |

- **ATT 流水线与 MGMT 兼容边界**：GATT Client 侧由 Nordic `BleManager` 串行队列执行宿主 GATT 操作，`WriteCommand` 支持有界流水线并在读写前插入 FIFO 栅栏；因公开 SDK 不开放底层控制器开关或密钥表写入，MGMT `SET_DISCOVERABLE`..`SET_ADVERTISING` 仅回传当前 `settings` 位图，`LOAD_LINK_KEYS`..`SET_BLOCKED_KEYS` 返回空成功。
- **GATT Peripheral 单属主隔离**：客体监听 `CID=4` 后，Rust 经 `Incoming` D-Bus 信号与 `SOCK_SEQPACKET` FD 探测本地服务表同步给宿主；`GattPeripheralManager` 强制单容器属主隔离，第二个容器注册时明确报错不覆盖既有服务。

### 会话生命周期、队列隔离与许可边界

- **会话锚点与双队列隔离**：每个容器与 `bt.sock` 建立一条 P2P D-Bus 连接（`dev.asl.Bluetooth1` at `/dev/asl/Bluetooth`）作为生命周期锚点。MGMT 通道内部隔离关键控制/连接事件（512 槽优先出队）与扫描结果（128 槽 `DROP_OLDEST`），防止扫描风暴挤丢关键事件。
- **断连回收与 60 s 空闲退出**：连接断开（`conn.closed().await`）时 Rust 立即关闭全部关联 BlueZ Reactor 句柄、监听与流中继，并回调 `BluetoothHost.releaseSession` 释放扫描租约、GATT 连接、广播集与 GATT Server 属主；全部会话归零满 60 s 自动退出并调用 `NativeBluetoothSession.shutdown()` 断开回调环。
- **BlueZ 5.88 零 GPL-2.0+ 隔离**：`libbluez_shared.so` 仅编译上游 BlueZ 5.88 中标注 `LGPL-2.1-or-later` 的 7 份共享源码搭配自研 epoll/timerfd Reactor，动态链接 `libc++_shared.so`，并受 `//bindings/bluez:bluez_license_audit_test` SPDX 与 `#include` 白名单门禁守护（许可文件清单见[第三方依赖](../../development/third-party.md)）。

### 模块与契约索引

| 位置 | 职责 |
| --- | --- |
| `bindings/bluez/` | BlueZ 5.88 LGPL-2.1+ 独立 16 KiB `.so`（`libbluez_shared.so`）、自研 epoll/timerfd Reactor 与许可审计门禁 |
| `contracts/dbus/`、`framework/dbus/` | `dev.asl.Bluetooth1` P2P D-Bus 单源契约与服务端底座 |
| `runtime/sentry/go/pkg/sentry/extensions/bluetooth/` | Sentry 薄转发壳：`AF_BLUETOOTH`、P2P D-Bus + `SCM_RIGHTS` 客户端、`EnsureSingleton` 自愈与 sysfs/uevent |
| `runtime/bluetooth/{rust,kotlin}/` | `libasl.bluetooth.so`（MGMT/SDP/BLE AD/流中继）与 `BluetoothService`（`AdapterMonitor`/`ScanArbiter`/`GattClientManager`/`BleAdvertisingManager`/`GattPeripheralManager`/`SocketStreamBridge`） |

## 能力边界与快速示例

- **不支持的接口**：`HCI_CHANNEL_RAW` / `HCI_CHANNEL_USER`、A2DP/HFP、经典 HID/PAN、固定 Classic L2CAP PSM 一律返回 `EOPNOTSUPP` 或 MGMT `NOT_SUPPORTED`（音频走 [AudioService](../media/audio.md)，外接键鼠/手柄经 Android 与 [GraphicsService](../graphics/desktop.md) 虚拟 `evdev` 透传）。

```sh
# 通过主机 Docker CLI 启用容器虚拟蓝牙
docker --context asl run -it --rm --label dev.asl.bluetooth=true ubuntu:24.04 bash
```
