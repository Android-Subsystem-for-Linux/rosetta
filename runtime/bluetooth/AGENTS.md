# runtime/bluetooth 模块约定

本文件覆盖宿主虚拟蓝牙服务（`runtime/bluetooth/android/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/devices/bluetooth.md](../../docs/subsystems/devices/bluetooth.md)。

## 模块边界

- `runtime/bluetooth/android`（包 `com.github.asl.sys.bluetooth`）只依赖 `//framework/{foundation,binder/runtime,process/runtime}`、`//contracts/parcel/process`、`//contracts/proto:bluetooth_proto_jvm`、现有 `io.grpc:grpc-okhttp` 与 Nordic BLE 库（`no.nordicsemi.android:ble:2.11.0`、`ble-ktx:2.11.0`），零新增原生 `.so`，**不依赖** `//runtime/core/android` 或 `//app`。
- 以 `@AutoService(TradeFactory::class)` 注册按需共享顶层单例工种 `TradeKey("bluetooth")`（`BluetoothTrade`、`TradeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 60.seconds)`、`retainSelf = true`），仅在容器声明 `dev.asl.bluetooth=true` 时由 `SentryTrade` 经 `EmployeeHost.ensureSingleton` 拉起，监听 `<dataDir>/run/bluetooth/bt.sock`（复用 `libasl.foundation.so` 的 `UnixServerSocketFactory` + `grpc-okhttp` `OkHttpServerBuilder`），零活跃会话持续 60 秒后自动回收，槽位紧张且零活跃会话时也可经 `trim()` 立即退出；Sentry 侧 `bluetooth.Stack` 拨号遇 `ENOENT`/`ECONNREFUSED` 时经 `EnsureSingleton("bluetooth")` 自动自愈拉起。移除 `//runtime/bluetooth/android` 后，未声明 `dev.asl.bluetooth=true` 的容器与 Boss 保持原行为。

## 关键不变量

- 仅使用 Android 公开 SDK API（`minSdk 29`、`targetSdk 37`），禁止 `@hide` 反射或特权签名权限；未授予运行时权限或设备无蓝牙硬件时平稳降级返回未上电/受限状态，绝不崩溃。
- 每个容器通过 `BluetoothHost.Session` 双向流绑定独立 `session_id`；流断开时立即释放该容器的全部扫描租约（`ScanArbiter`）、GATT 客户端连接（`GattClientManager`）、BLE 广播集（`BleAdvertisingManager`）、GATT 服务端（`GattPeripheralManager`）与 RFCOMM/L2CAP CoC 流（`SocketStreamBridge`）。
- `GattPeripheralManager` 在同一时刻仅归属单个容器会话：其他会话调用 `SyncGattServer`（`FAILED_PRECONDITION`）或 `GattServerEvents`（`PERMISSION_DENIED`）均显式拒绝，直到原拥有者会话断开释放后方允许接管。
- `ScanArbiter` 合并多容器 BLE 扫描租约并遵守 Android 30 秒内最多 5 次启停扫描的限流保护。
- 受系统保护的 GATT 服务（如 BLE HID `0x1812`）捕获 `SecurityException` 后稳定映射为标准 `ATT_ECODE_AUTHORIZATION`（`0x08`）。
