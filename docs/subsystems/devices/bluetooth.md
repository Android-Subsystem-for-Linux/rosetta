# 虚拟蓝牙（Bluetooth）

[文档目录](../../README.md) · [内核能力](../kernel/capabilities.md) · [总体架构](../../architecture/overview.md) · [模块职责](../../architecture/modules.md) · [运行指南](../../guide/running.md)

> 对应代码：`runtime/bluetooth/` · `bindings/bluez/` · `contracts/dbus/` · `runtime/core/go/sentry/pkg/sentry/extensions/bluetooth/`

**ASL 为声明 `dev.asl.bluetooth=true` 的容器提供基于公开 Android SDK API 的蓝牙虚拟化（零 root、零 Shizuku、零 `@hide` 反射）：在容器内暴露 `/sys/class/bluetooth/hci0` 与标准 Linux `AF_BLUETOOTH`（`BTPROTO_HCI` MGMT 1.19、`BTPROTO_L2CAP` 与 `BTPROTO_RFCOMM`），支持未修改的 BlueZ `bluetoothd`、`bluetoothctl`、Bleak / SimpleBLE / btleplug 与 Python `socket(AF_BLUETOOTH)` 直接扫描、连接 BLE GATT 外设、收发 RFCOMM 串口与 L2CAP CoC 数据流，以及 BLE Peripheral 广播与本地 GATT Server。** 未声明该注解的容器不加载虚拟控制器，`socket(AF_BLUETOOTH, ...)` 按原样返回 `EAFNOSUPPORT`。

## 整体架构

全部蓝牙协议转换（MGMT 1.19、基于上游 BlueZ 5.88 LGPL-2.1+ 的 ATT/GATT Server 与 Client、只读 SDP 应答器、BLE AD 解析以及会话/流多路复用）统一下沉至宿主按需共享单例工种 `BluetoothTrade`（`TradeKey("bluetooth")`、`TradeLaunchPolicy.SharedSingleton(EmptyArgument)`、`retainSelf = true`，60 秒零活跃会话自动退出）。Sentry Go 内核仅保留协议无关的薄转发层：控制面经点对点 D-Bus（`dev.asl.Bluetooth1`，Go `godbus/dbus/v5` ↔ Rust `zbus 6.7.0`，无 `dbus-daemon`，SASL `EXTERNAL` 鉴权）复用标准协议，数据面由 Rust 通过 `SCM_RIGHTS` 传递 `AF_UNIX` `SOCK_SEQPACKET` FD 直连 BlueZ/流中继；同时维护 `/sys/class/bluetooth/hci0` sysfs/uevent，无 gRPC/Protobuf、无手写二进制线协议、无 `3rdparty/ble` fork。若 `BluetoothTrade` 因空闲退出或被系统回收，Sentry 在下一次建链遇到 `ENOENT`/`ECONNREFUSED` 时经 `EnsureSingleton("bluetooth")` 自动拉起自愈。

```mermaid
flowchart LR
    subgraph Guest["容器进程（BlueZ / Bleak / PyBluez）"]
        App["bluetoothd · bluetoothctl · Bleak<br/>AF_BLUETOOTH + /sys/class/bluetooth/hci0"]
    end
    subgraph Sentry["Sentry Employee（Go 薄转发壳）"]
        VFS["/sys/class/bluetooth/hci0<br/>NETLINK_KOBJECT_UEVENT add"]
        Proxy["pkg/sentry/extensions/bluetooth<br/>P2P D-Bus (godbus) · HCI/L2CAP/RFCOMM 薄转发<br/>EnsureSingleton 自愈"]
    end
    subgraph Host["BluetoothTrade 按需单例 Employee（Kotlin + Rust + BlueZ LGPL）"]
        Native["libasl.bluetooth.so（Rust + Tokio + zbus + UniFFI 0.33）<br/>&lt;dataDir&gt;/run/bluetooth/bt.sock（P2P D-Bus dev.asl.Bluetooth1）<br/>MGMT 1.19 · SDP · BLE AD · 会话与流中继"]
        BlueZ["libbluez_shared.so（BlueZ 5.88 LGPL-2.1+）<br/>bt_att · gatt_db · bt_gatt_server · bt_gatt_client<br/>单线程 epoll/timerfd Reactor"]
        Kt["BluetoothTrade.HostBridge（Kotlin BluetoothHost）<br/>ScanArbiter · AdapterMonitor · GattClientManager (Nordic)<br/>BleAdvertisingManager · GattPeripheralManager · SocketStreamBridge"]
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
|---|---|---|
| `dev.asl.bluetooth` | `"true"` / `"false"`（缺省关闭） | 为当前独立容器在 Sentry 内挂载 `/sys/class/bluetooth/hci0`、投递 `bluetooth` `add` uevent、注册内核级 `AF_BLUETOOTH` 协议族，并经 `BluetoothDriver`（`ContainerDriver` SPI，归属可选 `split_bluetooth` Split APK）连接 `BluetoothTrade`。未知值报错；共享网络子容器不支持启用；未安装 `split_bluetooth` 时抛出 `FeatureNotInstalledException` |
| `dev.asl.bluetooth.socket` | 宿主机绝对路径 | 内部注解，由 `EngineTrade` 在 `sentrySpec` 中自动填充为 `<dataDir>/run/bluetooth/bt.sock`，供 Sentry 连接 |

```sh
# 通过 Docker CLI 启用容器蓝牙
docker --context asl run -it --rm \
  --label dev.asl.bluetooth=true \
  ubuntu:24.04 bash
```

容器若启用了 `dev.asl.bluetooth=true`，调用 `checkpoint` 时 Sentry 会直接拒绝（`EOPNOTSUPP`），因为实时蓝牙无线连接与 Android 宿主扫描/GATT 句柄不可跨快照迁移。

## 协议映射与能力边界

由于 Android 公开 SDK 不开放原始 HCI 控制器帧与任意 Classic L2CAP PSM，ASL 在 `libasl.bluetooth.so` 与 Android SDK 之间按业务语义分层映射：

| 能力域 | Guest Linux 接口 | 宿主实现与 Android 公开 API | 支持状态与边界 |
|---|---|---|---|
| 适配器发现与控制 | `/sys/class/bluetooth/hci0`、`HCIGETDEVLIST`/`HCIGETDEVINFO`/`HCIGETCONNLIST`、`BTPROTO_HCI` `HCI_CHANNEL_CONTROL`（MGMT 1.19） | `libasl.bluetooth.so` `mgmt` + `AdapterMonitor`（`BluetoothAdapter`/`BluetoothManager`） | 支持控制器枚举、通电状态同步（宿主蓝牙关闭或无权限时 `SetPowered` 返回 `RFKILLED`/`PERMISSION_DENIED`）、广播/扫描模式查询、已配对设备同步（`LoadLinkKeys`/只读缓存）与 `PairDevice`（`createBond()`）；无法在应用层静默开关系统蓝牙或改写系统永久名称 |
| BLE / 经典设备扫描 | MGMT `StartDiscovery` / `StopDiscovery`、`DeviceFound` / `Discovering` 事件 | `ScanArbiter`（`BluetoothLeScanner` + `BluetoothAdapter.startDiscovery()`） | 合并多容器扫描租约并守卫 Android 30 秒最多 5 次启动限频，新加入容器即时回放 15 秒内缓存设备；Android 12+ 使用 `BLUETOOTH_SCAN` `neverForLocation`，不申请定位权限 |
| BLE GATT Client | `BTPROTO_L2CAP` `CID=4`（ATT） | `libbluez_shared.so`（`bt_att` + `gatt_db` + `bt_gatt_server`）+ Nordic `BleManager`（`no.nordicsemi.android:ble:2.11.0` + `ble-ktx`） | 复用上游 BlueZ 5.88 LGPL-2.1+ 原生 ATT/GATT Server，完整实现 MTU 协商（连接后自动请求 517 字节 MTU）、主/次服务与特征/描述符发现、长读（`ReadBlob`）、带/不带响应写（`WriteCommand` 有界流水线 + 读/写前 FIFO 栅栏）、Prepared/Execute Write 与 CCCD 通知/指示订阅，所有宿主 GATT 操作由 Nordic `BleManager` 串行队列执行 |
| BLE GATT Server 与广播 | MGMT `AddAdvertising`/`RemoveAdvertising`/`SetAdvertising`；`BTPROTO_L2CAP` `CID=4` 被动监听 | `libasl.bluetooth.so` `ble_ad` + `libbluez_shared.so` `bt_gatt_client` + `BleAdvertisingManager` / `GattPeripheralManager`（`BluetoothLeAdvertiser` + `BluetoothGattServer`） | Rust `ble_ad` 解析标准 BLE AD 结构经 UniFFI 传递结构化 `NativeAdvertiseData`；客体监听 `CID=4` 后，Rust 向客体派发 `Incoming` D-Bus 信号并在 `Accept` 返回的 `SOCK_SEQPACKET` FD 上以 BlueZ `bt_gatt_client` 探测本地服务表同步至 Android `BluetoothGattServer`（自动过滤系统托管的 GAP `0x1800`/GATT `0x1801`），双向转发外部 Central 的读写与 Notify/Indicate；`GattPeripheralManager` 强制单容器属主隔离，第二个容器抢占时明确报错不覆盖既有服务 |
| 经典蓝牙 SDP 查询 | `BTPROTO_L2CAP` `PSM=1`（SDP） | `libasl.bluetooth.so` `sdp` + `BluetoothDevice.getUuids()` / `fetchUuidsWithSdp()` | 宿主内置最小只读 SDP 应答器，将宿主解析出的服务 UUID 集合实时合成 `ServiceSearchAttributeResponse`（支持续传分页与 SPP 等标准 Profile UUID） |
| 经典蓝牙 RFCOMM（SPP） | `BTPROTO_RFCOMM` `connect`/`bind`/`listen`/`accept` | `SocketStreamBridge`（`create[Insecure]RfcommSocketToServiceRecord` / `listenUsing[Insecure]RfcommWithServiceRecord`）+ UniFFI `NativeStreamHandle` | 未显式指定 UUID 时默认映射到标准 SPP UUID（`00001101-0000-1000-8000-00805f9b34fb`）；原生 Unix FD 生命周期完全留在 Rust 内，Kotlin 仅消费第一类流对象 `NativeStreamHandle`（`recv`/`send`/`closeStream`） |
| BLE L2CAP CoC（动态 PSM） | `BTPROTO_L2CAP` `SOCK_SEQPACKET` / `SOCK_STREAM` 动态 PSM（`>= 0x0080`） | `SocketStreamBridge`（`create[Insecure]L2capChannel(psm)` / `listenUsing[Insecure]L2capChannel()`，API 29+） | 支持 LE CoC 客户端发起与服务端动态 PSM 监听（`getsockname` 返回 Android 分配的实际 PSM） |
| 不支持能力（显式报错） | `HCI_CHANNEL_RAW` / `HCI_CHANNEL_USER`、音频 Profile（A2DP/HFP）、经典 HID/PAN、任意固定 Classic L2CAP PSM | — | 返回 `EOPNOTSUPP` 或 MGMT `NOT_SUPPORTED`；音频统一走 `AudioTrade`（`dev.asl.audio=true`），外接蓝牙手柄/键鼠已由 Android 经 `DisplayTrade` 的虚拟 `evdev` 透传 |

## 许可边界、权限模型与生命周期

- **BlueZ 5.88 零 GPL-2.0+ 隔离**：`libbluez_shared.so` 仅编译上游 BlueZ 5.88 中明确标注 `LGPL-2.1-or-later` 的 7 份共享核心源码（`src/shared/{att,gatt-db,gatt-server,gatt-client,gatt-helpers,queue,util}.{c,h}`）搭配自研 C/C++ epoll/timerfd 反应堆与 UUID 适配层（动态链接共享 `libc++_shared.so`，零 `lib/bluetooth/*` 或 `src/eir.h`），由构建期门禁 `//bindings/bluez:bluez_license_audit_test` 强制校验 SPDX 头与 `#include` 白名单，并随 APK 打包 `assets/licenses/bluetooth/BlueZ-LGPL-2.1.txt`。
- **权限声明与按需引导**：Android 12+（API 31+）仅声明 `BLUETOOTH_SCAN`（`neverForLocation`）、`BLUETOOTH_CONNECT`、`BLUETOOTH_ADVERTISE`，不索取位置权限；API 29–30 将旧版 `BLUETOOTH`/`BLUETOOTH_ADMIN`/`ACCESS_FINE_LOCATION` 严格限定在 `maxSdkVersion="30"`。`BluetoothRuntimePermission` 通过 `@AutoService(RuntimePermission::class)` 接入统一权限总览，无论通过系统权限弹窗还是系统设置授予权限，返回应用后均经 `onGranted` 回调 `@BinderService` 接口 `BluetoothControl.refreshAdapter()` 立即刷新状态并推送至已连接容器。
- **通道隔离、P2P 连接锚点与空闲回收**：每个容器与 `bt.sock` 建立一条 P2P D-Bus 连接（`dev.asl.Bluetooth1` at `/dev/asl/Bluetooth`），以连接自身作为容器会话生命周期锚点；MGMT 通道内部隔离关键控制/连接事件（512 槽优先出队）与扫描结果（128 槽 `DROP_OLDEST`），防止扫描风暴挤丢关键事件。容器退出或 P2P 连接断开（`conn.closed().await`）时，Rust 侧立即关闭全部关联的 BlueZ Reactor 句柄、监听与流中继，并回调 `BluetoothHost.releaseSession` 释放全部扫描租约、GATT 连接、广播集与 GATT Server 属主；全部容器会话归零且空闲满 60 秒后，`BluetoothTrade` 自动退出释放进程，关闭时调用 `NativeBluetoothSession.shutdown()` 显式断开 Kotlin ↔ Rust 回调环，后续容器建链时由 Sentry 经 `EnsureSingleton("bluetooth")` 透明自愈。

## 模块与契约索引

| 位置 | 职责 |
|---|---|
| `3rdparty/gvisor/pkg/abi/linux/socket.go` | 最小树内通用接缝 `RawSockAddr` / `NewRawSockAddr`（实现 `linux.SockAddr`）；全部蓝牙 UAPI 常量与地址结构保留在树外 `extensions/bluetooth/address.go` |
| `bindings/bluez/` | 上游 BlueZ 5.88 LGPL-2.1+ 独立 16 KB `.so`（`libbluez_shared.so`）、自研 C/C++ epoll/timerfd Reactor、`bindgen` Rust 封装（`asl_bluez`）与 `bluez_license_audit_test` 许可门禁 |
| `contracts/dbus/`、`framework/dbus/` | `dev.asl.Bluetooth1` P2P D-Bus 单源契约（自动生成 Go 客户端）与共享服务端底座 |
| `runtime/core/go/sentry/pkg/sentry/extensions/bluetooth/` | Sentry 树外薄转发壳：`AF_BLUETOOTH` 协议族（HCI/L2CAP/RFCOMM）、P2P D-Bus 客户端（`godbus/dbus/v5` + `SCM_RIGHTS`）、`EnsureSingleton` 自愈与 sysfs/uevent（零 ATT/MGMT/SDP 逻辑） |
| `runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/` | 共享 P2P D-Bus 连接与错误/FD 辅助、`SeqpacketClient` 与 `NETLINK_KOBJECT_UEVENT` 广播器 |
| `runtime/bluetooth/rust/` | `libasl.bluetooth.so`（Rust + Tokio + `zbus 6.7.0` + UniFFI 0.33）：`bt.sock` P2P D-Bus 服务（`dev.asl.Bluetooth1` + `SCM_RIGHTS`）、MGMT 1.19、基于 `asl_bluez` 的 ATT/GATT Server & Client 桥接、SDP、BLE AD 解析、流中继与 `BluetoothHost` 异步回调契约 |
| `runtime/bluetooth/kotlin/` | 按需共享单例工种 `BluetoothTrade`（60 s 空闲回收 + `HostBridge` 直接实现 `BluetoothHost`）、`BluetoothControl`、`AdapterMonitor`、`ScanArbiter`、`GattClientManager`（Nordic BLE）、`BleAdvertisingManager`、`GattPeripheralManager`（单属主隔离）与 `SocketStreamBridge`（`NativeStreamHandle`） |
