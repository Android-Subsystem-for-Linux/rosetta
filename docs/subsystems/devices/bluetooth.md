# 虚拟蓝牙（Bluetooth）

[文档目录](../../README.md) · [内核能力](../kernel/capabilities.md) · [总体架构](../../architecture/overview.md) · [模块职责](../../architecture/modules.md) · [运行指南](../../guide/running.md)

**ASL 为声明 `dev.asl.bluetooth=true` 的容器提供基于公开 Android SDK API 的蓝牙虚拟化（零 root、零 Shizuku、零 `@hide` 反射、零新增原生 `.so`）：在容器内暴露 `/sys/class/bluetooth/hci0` 与标准 Linux `AF_BLUETOOTH`（`BTPROTO_HCI` MGMT 1.19、`BTPROTO_L2CAP` 与 `BTPROTO_RFCOMM`），支持未修改的 BlueZ `bluetoothd`、`bluetoothctl`、Bleak / SimpleBLE / btleplug 与 Python `socket(AF_BLUETOOTH)` 直接扫描、连接 BLE GATT 外设、收发 RFCOMM 串口与 L2CAP CoC 数据流，以及 BLE Peripheral 广播与本地 GATT Server。** 未声明该注解的容器不加载虚拟控制器，`socket(AF_BLUETOOTH, ...)` 按原样返回 `EAFNOSUPPORT`。

## 整体架构

Android 的蓝牙硬件与系统状态归宿主机统一仲裁，因此采用**按需拉起的共享顶层单例工种**模型：独立进程 `BluetoothTrade`（`TradeKey("bluetooth")`、`TradeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 60.seconds)`、`retainSelf = true`）承载全部 Android Bluetooth SDK 交互，仅在首个声明 `dev.asl.bluetooth=true` 的容器启动时由 `SentryTrade` 经 `EmployeeHost.ensureSingleton` 拉起（空载零常驻进程；所有容器断开后空闲 60 秒自动回收，槽位紧张且零活跃会话时也可经 `trim()` 立即退出；若容器启动或重连时 `bt.sock` 已被回收，Sentry 侧经 `EnsureSingleton("bluetooth")` 自动自愈拉起），通过 `<dataDir>/run/bluetooth/bt.sock` 上的 gRPC-over-AF_UNIX 服务所有启用蓝牙的 Sentry 容器。

```mermaid
flowchart LR
    subgraph Guest["容器进程（BlueZ / Bleak / PyBluez）"]
        App["bluetoothd · bluetoothctl · Bleak<br/>AF_BLUETOOTH + /sys/class/bluetooth/hci0"]
    end
    subgraph Sentry["Sentry Employee（Go）"]
        VFS["/sys/class/bluetooth/hci0<br/>NETLINK_KOBJECT_UEVENT add"]
        Proto["pkg/sentry/extensions/bluetooth<br/>HCI MGMT 1.19 · L2CAP · ATT · SDP · RFCOMM"]
    end
    subgraph Host["BluetoothTrade 按需单例 Employee（Kotlin）"]
        UDS["gRPC over AF_UNIX<br/>&lt;dataDir&gt;/run/bluetooth/bt.sock"]
        Svc["BluetoothGrpcService<br/>会话结构化并发回收"]
        Arb["ScanArbiter（多容器合并扫描 + 5次/30s 限频）<br/>AdapterMonitor · GattClientManager (Nordic BLE)<br/>BleAdvertisingManager · GattPeripheralManager · SocketStreamBridge"]
    end
    SDK["Android 公开 Bluetooth SDK<br/>BluetoothLeScanner · BluetoothGatt · BluetoothGattServer<br/>BluetoothLeAdvertiser · BluetoothSocket (RFCOMM / L2CAP CoC)"]

    App -->|socket / ioctl / read / write| Proto
    App -->|sysfs / udev| VFS
    Proto <-->|asl.bluetooth.BluetoothHost| UDS
    UDS --> Svc --> Arb <--> SDK
```

## OCI 注解与启用方式

| 注解 | 允许值 | 行为 |
|---|---|---|
| `dev.asl.bluetooth` | `"true"` / `"false"`（缺省关闭） | 为当前独立容器在 Sentry 内挂载 `/sys/class/bluetooth/hci0`、投递 `bluetooth` `add` uevent、注册内核级 `AF_BLUETOOTH` 协议族，并连接 `BluetoothTrade`。未知值报错；共享网络子容器不支持启用 |
| `dev.asl.bluetooth.socket` | 宿主机绝对路径 | 内部注解，由 `EngineTrade` 在 `sentrySpec` 中自动填充为 `<dataDir>/run/bluetooth/bt.sock`，供 Sentry 连接 |

```sh
# 通过 Docker CLI 启用容器蓝牙
docker --context asl run -it --rm \
  --label dev.asl.bluetooth=true \
  ubuntu:24.04 bash
```

容器若启用了 `dev.asl.bluetooth=true`，调用 `checkpoint` 时 Sentry 会直接拒绝（`EOPNOTSUPP`），因为实时蓝牙无线连接与 Android 宿主扫描/GATT 句柄不可跨快照迁移。

## 协议映射与能力边界

由于 Android 公开 SDK 不开放原始 HCI 控制器帧与任意 Classic L2CAP PSM，ASL 在 Sentry 内核与 `BluetoothTrade` 之间按业务语义分层映射：

| 能力域 | Guest Linux 接口 | 宿主 Android 公开 API | 支持状态与边界 |
|---|---|---|---|
| 适配器发现与控制 | `/sys/class/bluetooth/hci0`、`HCIGETDEVLIST`/`HCIGETDEVINFO`/`HCIGETCONNLIST`、`BTPROTO_HCI` `HCI_CHANNEL_CONTROL`（MGMT 1.19） | `BluetoothAdapter`、`BluetoothManager` 系统广播 | 支持控制器枚举、通电状态同步（宿主蓝牙关闭或无权限时 `SetPowered` 返回 `RFKILLED`/`PERMISSION_DENIED`）、广播/扫描模式查询、已配对设备同步（`LoadLinkKeys`/只读缓存）与 `PairDevice`（`createBond()`）；无法在应用层静默开关系统蓝牙或改写系统永久名称 |
| BLE / 经典设备扫描 | MGMT `StartDiscovery` / `StopDiscovery`、`DeviceFound` / `Discovering` 事件 | `BluetoothLeScanner` + `BluetoothAdapter.startDiscovery()` | `ScanArbiter` 合并多容器扫描租约并守卫 Android 30 秒最多 5 次启动限频，新加入容器即时回放 15 秒内缓存设备；Android 12+ 使用 `BLUETOOTH_SCAN` `neverForLocation`，不申请定位权限 |
| BLE GATT Client | `BTPROTO_L2CAP` `CID=4`（ATT） | Nordic `BleManager`（`no.nordicsemi.android:ble:2.11.0` + `ble-ktx`）封装 `BluetoothGatt` | Sentry 复用修补后的 `3rdparty/ble`（`github.com/go-ble/ble/linux/att` `Server` + `NewHandleDB`），完整实现 MTU 协商、主/次服务与特征/描述符发现（含 `ReadByGroupType`/`ReadByType`/`FindInformation`/`FindByTypeValue`）、长读（`ReadBlob` 缓存）、带/不带响应写（`WriteCommand` 16 窗口流水线 + 读/写前 FIFO 栅栏）、Prepared/Execute Write 与 CCCD 通知/指示订阅，所有 GATT 操作在宿主由 `BleManager` 串行队列执行 |
| BLE GATT Server 与广播 | MGMT `AddAdvertising`/`RemoveAdvertising`/`SetAdvertising`；`BTPROTO_L2CAP` `CID=4` 被动监听 | `BluetoothLeAdvertiser.startAdvertisingSet()` + `BluetoothGattServer` | `BleAdvertisingManager` 解析标准 BLE AD 结构映射为 `AdvertiseData`；客体在 `CID=4` 监听后，Sentry 经 `3rdparty/ble` 的 `linux/gatt.Client` 探测本地服务表并同步至 Android `BluetoothGattServer`，由 `GattPeripheralManager` 双向转发外部 Central 的读写与 Notify/Indicate（系统托管的 GAP `0x1800`/GATT `0x1801` 自动过滤）；受限于 Android 单 UID 仅暴露一个本地 GATT Server，同一时刻仅允许单个容器会话独占归属，其余容器的 `SyncGattServer`/`GattServerEvents` 显式拒绝直至原会话释放 |
| 经典蓝牙 SDP 查询 | `BTPROTO_L2CAP` `PSM=1`（SDP） | `BluetoothDevice.getUuids()` + `fetchUuidsWithSdp()` | Sentry 内置最小只读 SDP 服务器，将宿主解析出的服务 UUID 集合实时合成 `ServiceSearchAttributeResponse`（支持 SPP 等标准 Profile UUID） |
| 经典蓝牙 RFCOMM（SPP） | `BTPROTO_RFCOMM` `connect`/`bind`/`listen`/`accept` | `create[Insecure]RfcommSocketToServiceRecord` / `listenUsing[Insecure]RfcommWithServiceRecord` | 经 `BluetoothHost.{Open,Listen,Accept}Stream` 双向 gRPC 流直连；未显式指定 UUID 时默认映射到标准 SPP UUID（`00001101-0000-1000-8000-00805f9b34fb`） |
| BLE L2CAP CoC（动态 PSM） | `BTPROTO_L2CAP` `SOCK_SEQPACKET` / `SOCK_STREAM` 动态 PSM（`>= 0x0080`） | `create[Insecure]L2capChannel(psm)` / `listenUsing[Insecure]L2capChannel()`（API 29+） | 支持 LE CoC 客户端发起与服务端动态 PSM 监听（`getsockname` 返回 Android 分配的实际 PSM） |
| 不支持能力（显式报错） | `HCI_CHANNEL_RAW` / `HCI_CHANNEL_USER`、音频 Profile（A2DP/HFP）、经典 HID/PAN、任意固定 Classic L2CAP PSM | — | 返回 `EOPNOTSUPP` 或 MGMT `NOT_SUPPORTED`；音频统一走 `AudioTrade`（`dev.asl.audio=true`），外接蓝牙手柄/键鼠已由 Android 经 `DisplayTrade` 的虚拟 `evdev` 透传 |

## 权限模型与生命周期

- **权限声明**：Android 12+（API 31+）仅声明 `BLUETOOTH_SCAN`（带 `android:usesPermissionFlags="neverForLocation"`）、`BLUETOOTH_CONNECT`、`BLUETOOTH_ADVERTISE`，不向用户索取位置权限；Android 10–11（API 29–30）将旧版 `BLUETOOTH`、`BLUETOOTH_ADMIN` 与 `ACCESS_FINE_LOCATION` 严格限定在 `maxSdkVersion="30"`。
- **按需引导**：`BluetoothPermissionRequest` 通过 `framework/foundation` 的 `@AutoService(RuntimePermissionRequest::class)` SPI 自动注册到统一权限框架（与通知权限及后续扩展能力共用 `DashboardPermissionsDialog` 单一入口弹窗），用户授权后经 `BossService` 与强类型 `@BinderService` 接口 `BluetoothControl.refreshAdapter()` 通知运行中的 `BluetoothTrade` 立即刷新适配器状态并推送至已连接容器。
- **事件通道隔离与结构化并发回收**：每个容器在 `BluetoothGrpcService.session()` 维持一条双向 gRPC 控制流，内部将关键控制/GATT 通知通道（512 槽优先出队）与扫描结果通道（128 槽 `DROP_OLDEST`）隔离，避免高频扫描风暴挤丢 GATT Notify 或断连事件；容器停止或 Sentry 进程退出时，gRPC 流断开即触发 `finally` 清理，自动释放该容器占用的全部扫描租约、GATT 连接、广播集、GATT Server 与 RFCOMM/L2CAP 监听套接字。

## 模块与契约索引

| 位置 | 职责 |
|---|---|
| `3rdparty/gvisor/pkg/abi/linux/bluetooth.go` | 最小树内 UAPI 补丁：`BTPROTO_*`、`SOL_*`、`BDADDR_*`、`HCI_*` 常量与 `SockAddrHCI`/`SockAddrL2`/`SockAddrRC` |
| `3rdparty/ble` | 组织 fork（`go-ble/ble` `rosetta` 分支）：零外部依赖的 ATT Server / GATT Client 协议栈与显式句柄表 `NewHandleDB` |
| `contracts/proto/asl/bluetooth/bluetooth.proto` | 跨 Go/Kotlin 单一 gRPC 契约（`asl.bluetooth.BluetoothHost`） |
| `runtime/core/sentry/pkg/sentry/extensions/bluetooth/` | Sentry 树外 `AF_BLUETOOTH` 协议族、MGMT 1.19、基于 `3rdparty/ble` 的 ATT Server/Client 桥接、只读 SDP、共享 `streamSocket`（L2CAP/RFCOMM）与 sysfs/uevent |
| `runtime/core/sentry/pkg/sentry/extensions/internal/hostdev/uevent.go` | `virtgpu`、`vinput` 与 `bluetooth` 共享的 `NETLINK_KOBJECT_UEVENT` 组播广播器 |
| `runtime/bluetooth/android/` | 按需共享单例工种 `BluetoothTrade`、`BluetoothControl`、`AdapterMonitor`、`ScanArbiter`、`GattClientManager`、`BleAdvertisingManager`、`GattPeripheralManager`、`SocketStreamBridge` 与 `BluetoothGrpcService` |
