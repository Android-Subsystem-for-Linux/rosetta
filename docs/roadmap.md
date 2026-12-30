# 远期能力路线图（Android 子系统封装候选）

[文档目录](README.md) · [总体架构](architecture/overview.md) · [模块职责](architecture/modules.md) · [验收结果](results/acceptance.md)

**本页记录面向普通未 Root App UID 的后续 Android 子系统封装方向与架构归属原则（均未落地；已落地能力见[总体架构](architecture/overview.md)与各子系统文档）。**

> **Role 与 Split 边界原则**：独立 Role（独立 Employee 进程）与独立 Split APK（分发边界）正交。仅在满足以下任一硬条件时才拆独立 Role：① 进程级硬冲突（Go 单运行时、`libtpms`/`pa_core` 进程全局状态、独立地址空间/seccomp）；② 多容器排他硬件仲裁（音频焦点、相机扇出、BLE 扫描限流、NPU 权重共享）；③ 易崩溃/泄漏闭源驱动故障域隔离；④ 重型第三方 `.so` 或特殊许可隔离。纯 Android SDK / 系统 NDK 且无全局冲突的能力一律归入 `base`（`sentry` / `asl-guest-agent` + 前台 Activity），不再增拆新 Role。

---

## P0 · 核心桌面、游戏与遥测补齐

| 方向 | 落地归属 | Android 接口 | Linux Guest 接口 | 备注与约束 |
|---|---|---|---|---|
| **真多头双 CRTC 扩展桌面** | 既有 `graphics` | `DisplayManager` + 多路 `ASurfaceControl` Tier 1 | `/dev/dri/card0` 新增第 2 组 `Connector`（`DP-1`）+ `CRTC` + `Plane` | 在已落地的单输出外接投屏上扩展手机+外接屏独立双桌面；需异构刷新率/DPI 双 `VsyncPresenter` |
| **动态 `vinput` 热插拔与游戏手柄** | 既有 `graphics` + `sentry` | `InputManager` / `InputDevice`（`SOURCE_GAMEPAD`/`JOYSTICK`） | 动态 `/dev/input/event*` + `/dev/input/js*` + uevent | 补齐 Box64 + Wine + `/dev/ntsync` + Vulkan 手柄游戏闭环 |
| **力反馈与触觉震动（`EV_FF`）** | 既有 `graphics` | `InputDevice.getVibratorManager()` / `VibratorManager`（31+） | `evdev` `EV_FF` 写回 | 需 `VIBRATE` 普通权限与 Guest→Host 反向通道 |
| **电池与供电状态（机身 + 外设）** | `base` + `sentry` + `graphics` | `BatteryManager` + `InputDevice.getBatteryState()`（31+） | `/sys/class/power_supply/{BAT0,AC,<hid-bat>}/*` | 让 `UPower`/桌面状态栏显示真实电量并移除隐藏电池图标的 CSS 绕行 |
| **功耗、热控与算力余量遥测** | `base` + `sentry` | `<android/thermal.h>`、`<android/system_health.h>`（36+）、`PowerMonitor`（35+） | `/sys/class/thermal/thermal_zone*`、`/sys/class/hwmon/*` | 零危险权限，按 API 35+/36+ 渐进暴露 |

---

## P1 · 桌面生态融合、安全认证与互联

| 方向 | 落地归属 | Android 接口 | Linux Guest 接口 | 约束 |
|---|---|---|---|---|
| **API 36+ 图层缓冲释放回调** | `framework/ndk` + `graphics` | `ASurfaceTransaction_setBufferWithRelease`（API 36 `dlsym`） | 宿主内部呈现优化 | API 29–35 自动回退现有 `OnComplete` 路径 |
| **机身与手柄传感器（IMU / 铰链角）** | `base` + `sentry` / `graphics` | `<android/sensor.h>`、`SensorDirectChannel`、`InputDevice.getSensorManager()`（31+） | Linux IIO / `iio-sensor-proxy` D-Bus / `INPUT_PROP_ACCELEROMETER` | >200 Hz 需 `HIGH_SAMPLING_RATE_SENSORS` |
| **GNSS 定位与原始卫星观测** | `base` + `sentry`（`SentryService` 租 `location` FGS） | `LocationManager`（NMEA / 原始伪距） | `/dev/ttyGPS0` + `gpsd` + `GeoClue2` D-Bus | `ACCESS_FINE_LOCATION` + `FOREGROUND_SERVICE_LOCATION` |
| **桌面门户核心套件（SAF / OpenURI / 通知 / 深浅色）** | `base`（`asl-guest-agent` + `sentry` + Activity） | SAF、`ACTION_VIEW`/`SEND` + `FileProvider`、`NotificationManager`、`UiModeManager` | `org.freedesktop.portal.{FileChooser,OpenURI,Settings}`、`Notifications` | 文件选择与分享需前台 Activity；通知复用已有 `POST_NOTIFICATIONS` |
| **NFC / 安全元件智能卡（PC/SC）** | `base`（`sentry` + 前台 Activity） | `NfcAdapter` + `SEService`（OMAPI） | `/run/pcscd/pcscd.comm`（兼容 `opensc`/`gpg-agent`/`ykman`） | `NFC` 普通权限，读卡按前台焦点路由 |
| **生物识别与硬件私钥库** | `base`（`asl-guest-agent` + `sentry`） | `BiometricPrompt`、`AndroidKeyStore`（TEE/StrongBox） | `fprintd` D-Bus、`ssh-agent` / PKCS#11、`org.freedesktop.secrets` | `USE_BIOMETRIC`；认证弹窗关联前台 Activity |
| **mDNS / DNS-SD 局域网发现** | `base`（网络网关 + `NsdManager`） | `NsdManager`（34+）+ `MulticastLock` | `org.freedesktop.Avahi` 代理或网关 mDNS 反射器 | 补齐 `sandbox` NAT 模式下 `.local` 发现，需适配 API 37 `ACCESS_LOCAL_NETWORK` |
| **API 37 NPU 缓冲与抢占管理** | 既有 `inference`（`InferenceService`） | API 37 `<android/npumanager/buffer.h>` | 集成进现有 KServe v2 + `dev.asl.Shm1` | 仅 API 37+ 且依赖设备 NPU HAL |

---

## P2 · 垂直与进阶能力

| 方向 | 落地归属 | 核心接口与说明 |
|---|---|---|
| **外设灯光与闪光灯 LED / 红外发射** | `graphics` + `sentry` / `base` | `LightsManager`（31+）→ `/sys/class/leds/*`、`CameraManager.setTorchMode`、`ConsumerIrManager` → `/dev/lirc0` |
| **打印、MPRIS 媒体卡片与只读网络状态** | `base`（`asl-guest-agent`） | `PrintManager` → `portal.Print`/本地 PDF IPP、`MediaSession` ↔ `org.mpris.MediaPlayer2`、只读 `NetworkMonitor`/`NetworkManager` |
| **Passkeys 凭据桥** | `base` | `CredentialManager`（34+）→ 虚拟 FIDO2/CTAP 或浏览器扩展桥 |
| **主机级 VPN / L3 TUN 桥** | `base`（`:supervisor` `VpnService`） | 虚拟 `/dev/net/tun` 或容器网段直通宿主机（Android 同机仅允许单一活跃 `VpnService`） |
| **宿主录屏与系统音频内录** | `camera` + `audio` + `CodecService` | `MediaProjectionManager` + `AudioPlaybackCaptureConfiguration`（共享投屏弹窗与 `mediaProjection` FGS） |
| **硬件 DRM（`MediaDrm`）** | 独立播放器 CDM 桥 | 仅自研播放器可用（受限闭源浏览器 CDM 签名校验） |
| **宿客联合 Perfetto 追踪** | `base` + `sentry` | `/dev/socket/traced_producer` + `<android/trace.h>` 拼合宿客纳秒级时间轴 |
