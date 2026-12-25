# runtime/bluetooth 模块约定

本文件覆盖宿主虚拟蓝牙原生协议层（`runtime/bluetooth/rust/`）与宿主服务（`runtime/bluetooth/kotlin/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。BlueZ LGPL 适配层见 [bindings/AGENTS.md](../../bindings/AGENTS.md)，架构设计见 [docs/subsystems/devices/bluetooth.md](../../docs/subsystems/devices/bluetooth.md)。

## 模块边界

- `bindings/bluez` 从上游 `@bluez`（5.88）仅编译 7 份 `LGPL-2.1-or-later` `src/shared/*` 源码与自研 `bindings/bluez/cpp/` epoll/timerfd Reactor/UUID 适配层，产出 16 KB 对齐独立共享库 `libbluez_shared.so`（动态链接 `libc++_shared.so`）与 `bindgen` Rust 封装 `asl_bluez`（`bindings/bluez/rust/`），由 `//bindings/bluez:bluez_license_audit_test` 强制零 GPL-2.0+ 门禁。
- `runtime/bluetooth/rust`（`libasl.bluetooth.so`，Rust + Tokio + `zbus 6.7.0` + UniFFI 0.33）组合 `//bindings/bluez/rust`、`//framework/dbus` 与 `//contracts/dbus`，在 `<dataDir>/run/bluetooth/bt.sock` 暴露点对点 D-Bus 接口 `dev.asl.Bluetooth1`（`/dev/asl/Bluetooth`，无 `dbus-daemon`，SASL `EXTERNAL` 鉴权 + `SCM_RIGHTS` 传递 `SOCK_SEQPACKET` FD），承载 MGMT 1.19、BlueZ ATT/GATT Server & Client 桥接、只读 SDP、BLE AD 解析、RFCOMM/L2CAP 流中继，并通过 UniFFI 异步 foreign callback trait `BluetoothHost` 与 `NativeStreamHandle` 直调 Kotlin。
- `runtime/bluetooth/kotlin`（包 `com.github.asl.sys.bluetooth`，归属可选 `split_bluetooth` Split APK，同包打包 `libasl.bluetooth.so`、`libbluez_shared.so` 与 BlueZ 许可证）只依赖 `//framework/{foundation/kotlin,binder/runtime,process/api}`、`//contracts/parcel/process` 与 `//framework/container/kotlin:driver`、同域私有 UniFFI 绑定 `bluetooth_uniffi`（`//runtime/bluetooth/rust`）与 Nordic BLE 库（`no.nordicsemi.android:ble:2.11.0`、`ble-ktx:2.11.0`），零 gRPC/Protobuf 依赖，**不依赖**任何其他 `runtime/*` 兄弟模块或 `//app`，并在 `BUILD.bazel` 导出 `src/main/AndroidManifest.xml` 供 `base` 聚合权限。
- 以 `@AutoService(EmployeeFactory::class)` 注册按需共享顶层单例服务 `EmployeeType("bluetooth")`（`BluetoothService`，继承 `ManagedSessionService`、`EmployeeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 60.seconds)`、`retainSelf = true`），并以 `@AutoService(ContainerDriver::class)` 注册 `BluetoothDriver`，仅在容器声明 `dev.asl.bluetooth=true` 时由 `SentryService` 经 `EmployeeHost.ensureSingleton` 拉起；全部容器会话归零且空闲满 60 秒后自动退出（并响应 `trim()`），后续容器建链时由 Sentry `EnsureSingleton("bluetooth")` 透明自愈。未安装 `split_bluetooth` 时请求 `dev.asl.bluetooth=true` 抛出 `FeatureNotInstalledException`，未声明蓝牙的容器与 Supervisor 保持原行为。

## 关键不变量

- 仅使用 Android 公开 SDK API（`minSdk 29`、`targetSdk 37`），禁止 `@hide` 反射或特权签名权限；未授予运行时权限或设备无蓝牙硬件时平稳降级返回未上电/受限状态，绝不崩溃。
- `libbluez_shared.so` 严禁引入任何 BlueZ GPL-2.0+ 源码或头文件（`lib/bluetooth/*`、`src/eir.h`、`src/sdpd*`），APK 必须打包 `@bluez//:COPYING.LIB` 至 `assets/licenses/bluetooth/BlueZ-LGPL-2.1.txt`。
- 所有 BlueZ C 对象（`bt_att`/`gatt_db`/`bt_gatt_server`/`bt_gatt_client`）严格运行在唯一 `asl-bt-reactor` 线程，外部 Tokio 异步任务只能经 `ReactorPoster` 投递；每个容器对应一条 P2P D-Bus 连接，连接断开（`conn.closed().await`）时 Rust 立即回收本会话全部 Reactor 句柄/监听/流中继并回调 `BluetoothHost.releaseSession` 清理全部扫描租约、GATT 连接、广播集与 GATT Server；`BluetoothService.onClose()` 必须先调 `NativeBluetoothSession.shutdown()` 显式释放 `Arc<dyn BluetoothHost>` 断开跨语言引用环。
- `ScanArbiter` 合并多容器 BLE 扫描租约并遵守 Android 30 秒内最多 5 次启停扫描的限流保护；`GattPeripheralManager` 强制单容器 GATT Server 属主隔离；受系统保护的 GATT 服务（如 BLE HID `0x1812`）捕获 `SecurityException` 后稳定映射为标准 `ATT_ECODE_AUTHORIZATION`（`0x08`）。
