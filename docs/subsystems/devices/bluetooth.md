# 虚拟蓝牙（Bluetooth）

[文档目录](../../README.md) · [内核能力](../kernel/capabilities.md) · [总体架构](../../architecture/overview.md) · [模块职责](../../architecture/modules.md) · [运行指南](../../guide/running.md)

> 对应代码：`runtime/bluetooth/` · `bindings/bluez/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/bluetooth/`

**ASL 为开启 `dev.asl.bluetooth=true` 的容器提供基于公开 Android SDK API 的蓝牙虚拟化（零 root、零 Shizuku、零 `@hide` 反射）。** 容器内直接暴露 `/sys/class/bluetooth/hci0` 与标准 Linux `AF_BLUETOOTH`（`BTPROTO_HCI` MGMT 1.19、`BTPROTO_L2CAP` 与 `BTPROTO_RFCOMM`），支持未修改的 BlueZ、Bleak / SimpleBLE / btleplug 与 Python `socket(AF_BLUETOOTH)` 执行扫描、BLE GATT、RFCOMM、L2CAP CoC 与 BLE 外设广播；未声明该注解的容器按原样返回 `EAFNOSUPPORT`。

## 整体架构

蓝牙虚拟化按“宿主协议引擎 + Sentry 薄转发壳”两层解耦，统一经 P2P D-Bus 与 `AF_UNIX SOCK_SEQPACKET` 协作：

- **宿主 `BluetoothService`**：按需共享单例服务（`EmployeeType("bluetooth")`、`EmployeeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 60.seconds)`、`retainSelf = true`，60 秒零活跃会话自动退出）。全部协议转换均在宿主侧完成，包括 MGMT 1.19、基于上游 BlueZ 5.88 LGPL-2.1+ 的 ATT / GATT Server 与 Client、只读 SDP 应答器、BLE AD 解析以及会话与流多路复用。
- **Sentry Go 薄代理**：内核扩展仅保留协议无关的转发层与 `/sys/class/bluetooth/hci0` sysfs / uevent 维护。控制面经点对点 D-Bus（`dev.asl.Bluetooth1`，Go `godbus/dbus/v5` ↔ Rust `zbus 6.7.0`，SASL `EXTERNAL` 鉴权，不依赖 `dbus-daemon`）通信；数据面由 Rust 经 `SCM_RIGHTS` 传递 `AF_UNIX SOCK_SEQPACKET` FD 直连 BlueZ 与流中继。
- **自愈重建**：若 `BluetoothService` 因空闲退出或被系统回收，Sentry 在下一次建链遇 `ENOENT` 或 `ECONNREFUSED` 时经 `EnsureSingleton("bluetooth")` 自动拉起并恢复连接。

```mermaid
flowchart LR
    subgraph Guest["容器进程（BlueZ / Bleak / PyBluez）"]
        App["bluetoothd · bluetoothctl · Bleak<br/>AF_BLUETOOTH + /sys/class/bluetooth/hci0"]
    end
    subgraph Sentry["Sentry Employee（Go 薄转发壳）"]
        VFS["/sys/class/bluetooth/hci0<br/>NETLINK_KOBJECT_UEVENT add"]
        Proxy["pkg/sentry/extensions/bluetooth<br/>P2P D-Bus (godbus) · HCI/L2CAP/RFCOMM 薄转发<br/>EnsureSingleton 自愈"]
    end
    subgraph Host["BluetoothService 按需单例 Employee（Kotlin + Rust + BlueZ LGPL）"]
        Native["libasl.bluetooth.so（Rust + Tokio + zbus + UniFFI 0.33）<br/>&lt;dataDir&gt;/run/bluetooth/bt.sock（P2P D-Bus dev.asl.Bluetooth1）<br/>MGMT 1.19 · SDP · BLE AD · 会话与流中继"]
        BlueZ["libbluez_shared.so（BlueZ 5.88 LGPL-2.1+）<br/>bt_att · gatt_db · bt_gatt_server · bt_gatt_client<br/>单线程 epoll/timerfd Reactor"]
        Kt["BluetoothService.HostBridge（Kotlin BluetoothHost）<br/>ScanArbiter · AdapterMonitor · GattClientManager (Nordic)<br/>BleAdvertisingManager · GattPeripheralManager · SocketStreamBridge"]
    end
    SDK["Android 公开 Bluetooth SDK<br/>BluetoothLeScanner · BluetoothGatt · BluetoothGattServer<br/>BluetoothLeAdvertiser · BluetoothSocket (RFCOMM / L2CAP CoC)"]

    App -->|socket / ioctl / read / write| Proxy
    App -->|sysfs / udev| VFS
    Proxy <-->|"P2P D-Bus + SCM_RIGHTS<br/>AF_UNIX SOCK_SEQPACKET"| Native
    Native <-->|"bindgen FFI"| BlueZ
    Native <-->|"UniFFI 0.33 async BluetoothHost"| Kt
    Kt <--> SDK
```

## OCI 注解与启用方式

| 注解 | 允许值 | 行为 |
| --- | --- | --- |
| `dev.asl.bluetooth` | `"true"` / `"false"`（缺省关闭） | 为独立容器挂载 `/sys/class/bluetooth/hci0`、投递 `add` uevent、注册 `AF_BLUETOOTH` 协议族，并经 `BluetoothDriver` SPI（归属可选 `split_bluetooth`）连接 `BluetoothService`。未知值报错，不支持共享网络子容器，缺包抛出 `FeatureNotInstalledException` |
| `dev.asl.bluetooth.socket` | 宿主机绝对路径 | 内部注解，由 `EngineService` 在 `sentrySpec` 中填充为 `<dataDir>/run/bluetooth/bt.sock` 供 Sentry 连接 |

```sh
# 通过 Docker CLI 启用容器蓝牙
docker --context asl run -it --rm \
  --label dev.asl.bluetooth=true \
  ubuntu:24.04 bash
```

启用 `dev.asl.bluetooth=true` 的容器调用 `checkpoint` 时，Sentry 直接返回 `EOPNOTSUPP`——实时蓝牙连接与宿主扫描/GATT 句柄不可跨快照迁移。

## 协议映射与能力边界

由于 Android 公开 SDK 不开放原始 HCI 帧与任意 Classic L2CAP PSM，ASL 在 `libasl.bluetooth.so` 与 Android SDK 之间按业务语义分层映射：

| 能力域 | Guest Linux 接口 | 宿主实现与 Android API | 支持状态与边界 |
| --- | --- | --- | --- |
| **适配器发现与控制** | `/sys/class/bluetooth/hci0`、HCI ioctl、`HCI_CHANNEL_CONTROL`（MGMT 1.19） | `mgmt` + `AdapterMonitor`（`BluetoothAdapter` / `BluetoothManager`） | 支持枚举、通电状态同步、广播/扫描查询、已配对设备同步与 `PairDevice`（`createBond()`）；应用层不能静默开关系统蓝牙或改写系统永久名，关闭或无权限时 `SetPowered` 返回 `RFKILLED` / `PERMISSION_DENIED` |
| **BLE / 经典扫描** | MGMT `StartDiscovery` / `StopDiscovery`、`DeviceFound` / `Discovering` | `ScanArbiter`（`BluetoothLeScanner` + `startDiscovery()`） | 合并多容器扫描租约并守卫 30 s 最多 5 次启动限频，新容器即时回放 15 s 缓存设备；Android 12+ 使用 `BLUETOOTH_SCAN` `neverForLocation` |
| **BLE GATT Client** | `BTPROTO_L2CAP` `CID=4`（ATT） | `libbluez_shared.so`（`bt_att` / `gatt_db` / `bt_gatt_server`）+ Nordic `BleManager`（`2.11.0`） | 完整支持 MTU 协商（连接后自动请求 517 B）、服务/特征/描述符发现、长读（`ReadBlob`）、带/不带响应写、Prepared/Execute Write 与 CCCD 订阅 |
| **BLE GATT Server 与广播** | MGMT `*Advertising`、`BTPROTO_L2CAP` `CID=4` 被动监听 | `ble_ad` + `libbluez_shared.so`（`bt_gatt_client`）+ `BleAdvertisingManager` / `GattPeripheralManager` | 结构化解析 BLE AD 广播；本地监听 `CID=4` 后同步服务表至 `BluetoothGattServer` 并双向转发外部读写与 Notify/Indicate，自动过滤系统托管的 GAP `0x1800` / GATT `0x1801` |
| **经典蓝牙 SDP** | `BTPROTO_L2CAP` `PSM=1`（SDP） | `sdp` + `BluetoothDevice.getUuids()` / `fetchUuidsWithSdp()` | 最小只读 SDP 应答器，按宿主 UUID 集合实时合成 `ServiceSearchAttributeResponse`（支持分页与 SPP 等标准 Profile） |
| **经典蓝牙 RFCOMM** | `BTPROTO_RFCOMM` `connect` / `bind` / `listen` / `accept` | `SocketStreamBridge` + UniFFI `NativeStreamHandle` | 未指定 UUID 时默认映射标准 SPP UUID；原生 Unix FD 生命周期留在 Rust，Kotlin 仅消费 `NativeStreamHandle` |
| **BLE L2CAP CoC** | `BTPROTO_L2CAP` `SOCK_SEQPACKET` / `SOCK_STREAM` 动态 PSM（`>= 0x0080`） | `SocketStreamBridge`（`create/listenUsing*L2capChannel`，API 29+） | 支持客户端发起与服务端动态 PSM 监听，`getsockname` 返回 Android 分配的实际 PSM |
| **不支持能力** | `HCI_CHANNEL_RAW` / `USER`、A2DP/HFP、经典 HID/PAN、固定 Classic L2CAP PSM | — | 返回 `EOPNOTSUPP` 或 MGMT `NOT_SUPPORTED`；音频走 `AudioService`，外接键鼠/手柄经 Android 与 `GraphicsService` 虚拟 `evdev` 透传 |

- **ATT 流水线与串行化**：GATT Client 侧由 Nordic `BleManager` 串行队列执行全部宿主 GATT 操作，`WriteCommand` 支持有界流水线并在读写前插入 FIFO 栅栏保证顺序一致。
- **MGMT no-op 兼容边界**：因公开 Android SDK 不开放底层控制器开关或密钥表写入，MGMT `SET_DISCOVERABLE`..`SET_ADVERTISING` 仅回传当前 `settings` 位图，`LOAD_LINK_KEYS`..`SET_BLOCKED_KEYS`（含 `SET_IO_CAPABILITY`/`SET_DEVICE_ID`/`SET_SCAN_PARAMS`）返回空成功。
- **GATT Peripheral 单属主隔离**：客体监听 `CID=4` 后，Rust 向客体派发 `Incoming` D-Bus 信号并在 `Accept` 返回的 `SOCK_SEQPACKET` FD 上通过 BlueZ `bt_gatt_client` 探测本地服务表同步给宿主。`GattPeripheralManager` 强制单容器属主隔离，第二个容器尝试注册时明确报错，不覆盖既有服务。

## 许可边界、权限模型与生命周期

- **BlueZ 5.88 零 GPL-2.0+ 隔离**：`libbluez_shared.so` 仅编译上游 BlueZ 5.88 中标注 `LGPL-2.1-or-later` 的 7 份共享源码（`src/shared/{att,gatt-db,gatt-server,gatt-client,gatt-helpers,queue,util}.{c,h}`），搭配自研 C/C++ epoll/timerfd 反应堆与 UUID 适配层，动态链接共享 `libc++_shared.so`。构建期门禁 `//bindings/bluez:bluez_license_audit_test` 校验 SPDX 头与 `#include` 白名单，并随 APK 打包 `assets/licenses/bluetooth/BlueZ-LGPL-2.1.txt`。
- **权限声明与即时刷新**：Android 12+（API 31+）仅声明 `BLUETOOTH_SCAN`（`neverForLocation`）、`BLUETOOTH_CONNECT` 与 `BLUETOOTH_ADVERTISE`，不索取位置权限；API 29–30 将旧版权限与 `ACCESS_FINE_LOCATION` 限定在 `maxSdkVersion="30"`。`BluetoothRuntimePermission` 经 `@AutoService(RuntimePermission::class)` 接入统一权限总览，授权返回应用后由 `onGranted` 回调 `BluetoothControl.refreshAdapter()` 立即同步状态至已连接容器。
- **会话锚点与队列隔离**：每个容器与 `bt.sock` 建立一条 P2P D-Bus 连接（`dev.asl.Bluetooth1` at `/dev/asl/Bluetooth`），以该连接作为会话生命周期锚点。MGMT 通道内部隔离关键控制/连接事件（512 槽优先出队）与扫描结果（128 槽 `DROP_OLDEST`），防止扫描风暴挤丢关键事件。
- **60 s 空闲回收与自愈**：容器退出或 P2P 连接断开（`conn.closed().await`）时，Rust 立即关闭全部关联 BlueZ Reactor 句柄、监听与流中继，并回调 `BluetoothHost.releaseSession` 释放扫描租约、GATT 连接、广播集与 GATT Server 属主。全部会话归零且空闲满 60 秒后，`BluetoothService` 自动退出并调用 `NativeBluetoothSession.shutdown()` 断开 Kotlin ↔ Rust 回调环；后续容器建链时由 Sentry 经 `EnsureSingleton("bluetooth")` 透明自愈。

## 模块与契约索引

| 位置 | 职责 |
| --- | --- |
| `3rdparty/gvisor/pkg/abi/linux/socket.go` | 最小树内通用接缝 `RawSockAddr` / `NewRawSockAddr`；全部蓝牙 UAPI 常量与地址结构位于树外 `extensions/bluetooth/address.go` |
| `bindings/bluez/` | BlueZ 5.88 LGPL-2.1+ 独立 16 KB `.so`（`libbluez_shared.so`）、自研 epoll/timerfd Reactor、`asl_bluez` 封装与许可审计门禁 |
| `contracts/dbus/`、`framework/dbus/` | `dev.asl.Bluetooth1` P2P D-Bus 单源契约（自动生成 Go 客户端）与服务端底座 |
| `runtime/sentry/go/pkg/sentry/extensions/bluetooth/` | Sentry 薄转发壳：`AF_BLUETOOTH` 协议族、P2P D-Bus + `SCM_RIGHTS` 客户端、`EnsureSingleton` 自愈与 sysfs / uevent |
| `runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/` | 共享 P2P D-Bus 辅助、`SeqpacketClient` 与 `NETLINK_KOBJECT_UEVENT` 广播器 |
| `runtime/bluetooth/rust/` | `libasl.bluetooth.so`：P2P D-Bus 服务、MGMT 1.19、`asl_bluez` ATT / GATT 桥接、SDP、BLE AD 解析、流中继与 `BluetoothHost` 契约 |
| `runtime/bluetooth/kotlin/` | `BluetoothService` 单例、`BluetoothControl`、`AdapterMonitor`、`ScanArbiter`、`GattClientManager`、`BleAdvertisingManager`、`GattPeripheralManager` 与 `SocketStreamBridge` |
