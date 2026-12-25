# runtime/usb 模块约定

本文件覆盖宿主 USB 原始设备直通原生服务层（`runtime/usb/rust/`）与宿主服务（`runtime/usb/kotlin/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/devices/usb.md](../../docs/subsystems/devices/usb.md)。

## 模块边界

- `runtime/usb/rust`（`libasl.usb.so`，Rust + Tokio + `zbus 6.7.0` + UniFFI 0.33）组合 `//framework/dbus` 与 `//contracts/dbus`，在 `<dataDir>/run/usb/usb.sock` 暴露点对点 D-Bus 接口 `dev.asl.Usb1`（`/dev/asl/Usb`，无 `dbus-daemon`，SASL `EXTERNAL` 鉴权 + `SCM_RIGHTS` 传递真实内核 `usbdevfs` FD），维护设备拓扑快照、稳定端口槽位分配、合成二进制描述符与连接级租约跟踪，并通过 UniFFI 异步 foreign callback trait `UsbHost` 直调 Kotlin。
- `runtime/usb/kotlin`（包 `com.github.asl.sys.usb`，归属可选 `split_usb` Split APK，同包打包 `libasl.usb.so`）只依赖 `//framework/{foundation/kotlin,binder/runtime,process/runtime}`、`//contracts/parcel/process`、`//framework/container/kotlin:driver` 与同域私有 UniFFI 绑定 `usb_uniffi`（`//runtime/usb/rust`），零 gRPC/Protobuf 依赖，**不依赖**任何其他 `runtime/*` 兄弟模块或 `//app`，并在 `BUILD.bazel` 导出 `src/main/AndroidManifest.xml` 供 `base` 聚合 `android.hardware.usb.host`（`required="false"`）与 `FOREGROUND_SERVICE_CONNECTED_DEVICE` 权限。
- 以 `@AutoService(RoleFactory::class)` 注册按需共享顶层单例角色 `RoleKey("usb")`（`UsbRole`、`RoleLaunchPolicy.SharedSingleton(EmptyArgument)`、`retainSelf = true`），并以 `@AutoService(ContainerDriver::class)` 注册 `UsbDriver`，仅在容器声明 `dev.asl.usb=true` 时由 `SentryRole` 经 `EmployeeHost.ensureSingleton` 拉起；全部容器会话与设备租约归零且空闲满 60 秒后自动退出（并响应 `trim()`），后续容器建链时由 Sentry `EnsureSingleton("usb")` 透明自愈。未安装 `split_usb` 时请求 `dev.asl.usb=true` 抛出 `FeatureNotInstalledException`，未声明 USB 的容器与 Boss 保持原行为。

## 关键不变量

- 控制面仅使用 Android 公开 SDK API（`UsbManager` / `UsbDevice` / `UsbDeviceConnection`，`minSdk 29`、`targetSdk 37`），禁止 `@hide` 反射或特权签名权限；未授予某设备权限时，`O_RDONLY` 列举仍可零弹窗读取元信息，仅 `O_RDWR` 首次打开经 `UsbPermissionCoordinator`（单飞去重 + 60 s 弹窗超时；Sentry 侧 `OpenDevice` 上限 90 s）请求系统授权；无 USB Host 硬件或权限被拒时返回明确错误（`ENODEV` / `EACCES`），绝不崩溃。
- `UsbSessionHost` 在 `openDevice` 成功后同步调用 `NativeUsbFd.fromRawFd(conn.fileDescriptor)`（内部 `F_DUPFD_CLOEXEC` 复制内核 `usbdevfs` open file description 交由 Rust 托管），随后在 `finally` 立即关闭 Java `UsbDeviceConnection`（Linux `usbdevfs` 按内核 `struct file` 引用计数保活直至 Sentry 关闭其 `SCM_RIGHTS` FD），避免在 Java 侧积压连接句柄；`UsbRole.close()` 须先关闭 `UsbDeviceMonitor` 与 `UsbPermissionCoordinator`（立即解除在途权限弹窗阻塞），再调 `NativeUsbSession.shutdown()` 显式释放 `Arc<dyn UsbHost>` 断开跨语言引用环。
- 生产代码严禁手写 `extern "C"`（由 `//bazel/lint:no_handwritten_c_ffi` 门禁）；`dup`/`fcntl` 统一使用 `rustix`，绝不引入多余 C 胶水。
- 首个设备租约激活时经 `EmployeeEnvironment.acquireForegroundService(ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)` 租借 `connectedDevice` FGS，最后一个租约释放后归还；租借失败不阻断设备使用，仅记录降级日志。
