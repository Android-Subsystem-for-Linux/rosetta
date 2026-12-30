# runtime/bluetooth 模块约定

本文件覆盖宿主蓝牙虚拟化扩展 `runtime/bluetooth/{kotlin,rust}/`，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。BlueZ LGPL 封装见 [bindings/AGENTS.md](../../bindings/AGENTS.md)，架构见 [docs/subsystems/devices/bluetooth.md](../../docs/subsystems/devices/bluetooth.md)。

## 模块边界

- `runtime/bluetooth/kotlin` 仅依赖 `framework/{foundation/kotlin/core,binder/runtime,process/api,container/kotlin/driver}`、`contracts/parcel/process`、同域 `bluetooth_uniffi` 与 Nordic BLE（零 gRPC/Proto、零兄弟 `runtime/*`、零 `//app`）；归属可选 `split_bluetooth`（缺装抛 `FeatureNotInstalledException`）。
- `BluetoothService` 为按需共享单例（`SharedSingleton(idleTimeout = 60s)`、`retainSelf = true`），经 `libasl.bluetooth.so` 在 `<dataDir>/run/bluetooth/bt.sock` 暴露 P2P D-Bus `dev.asl.Bluetooth1`（`SCM_RIGHTS` 传递 `SOCK_SEQPACKET` FD），空闲退出后由 Sentry 透明自愈。

## 关键不变量与雷区

- **公开 SDK 与优雅降级**：严格使用 Android 公开 API（`minSdk 29`、`targetSdk 37`），禁止 `@hide` 反射或特权权限；无权限或无蓝牙硬件时平稳返回未上电/受限态，绝不崩溃。
- **BlueZ LGPL 红线**：`bindings/bluez` 仅编 7 份 `LGPL-2.1-or-later` `src/shared/*`，严禁 GPL-2.0+ 源码或头文件（由 `bluez_license_audit_test` 守护），APK 打包 `COPYING.LIB`。
- **单 Reactor 线程与跨语言环释放**：所有 BlueZ C 对象（`bt_att`/`gatt_db`/`bt_gatt_*`）严格限定在唯一 `asl-bt-reactor` 线程，外部 Tokio 任务只能经 `ReactorPoster` 投递；每容器断连时立即清理本会话全部句柄/扫描/GATT/广播；`BluetoothService.onClose()` **必须先调 `NativeBluetoothSession.shutdown()`** 释放 `Arc<dyn BluetoothHost>` 断开跨语言引用环。
- **扫描限流与受保护 GATT**：`ScanArbiter` 合并多容器租约并遵守 Android 30 秒最多 5 次启停扫描限制；`GattPeripheralManager` 强制单容器属主隔离；系统受保护服务（如 HID `0x1812`）捕获 `SecurityException` 后稳定映射为 `ATT_ECODE_AUTHORIZATION` (`0x08`)。
