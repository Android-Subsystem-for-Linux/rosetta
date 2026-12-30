# 潜在可封装 Android 子系统清单（按实现 Unit 分类）

本文基于仓库当前锁定的构建基线（`minSdk 29` / `compileSdk 37.2` / `NDK 30`，见 [`android_versions.bzl`](../../bazel/toolchains/android_versions.bzl)）以及已落地的核心与扩展 Employee（见 [`overview.md`](../architecture/overview.md)），梳理后续值得向 Linux Guest 封装的 Android 能力。所有条目均面向未 Root 的普通 App UID，按**主题分类**与**独立实现 Unit**列出。

> **优先级说明**：**P0** = 补齐现有桌面/游戏/开发短板或解锁完整 Linux 生态；**P1** = 强增强/专业场景刚需；**P2** = 垂直、锦上添花或前沿能力。
>
> **EmployeeType 与 Split 边界原则**：是否拆成独立 `EmployeeType`（独立 Employee 进程）与是否拆成独立 Split APK（分发边界）相互独立。只有满足以下任一硬条件时才拆独立 `EmployeeType`：① 存在进程级硬冲突（例如 Go 单运行时、`libtpms`/`pa_core` 的进程全局 C 状态，或需要独立地址空间/seccomp）；② 多个容器争用同一排他硬件、需要强仲裁（例如音频焦点与混音、相机排他扇出、BLE 扫描限流、NPU 与权重共享）；③ 闭源驱动易崩溃或易泄漏，需要独立故障域隔离（例如 GPU/Vulkan、MediaCodec/CameraX/NPU HAL）；④ 包含重型第三方 `.so`/资产，或有特殊许可证隔离要求。**如果是纯 Android SDK / 系统 NDK、没有全局排他冲突、也不带重型第三方库的基础能力，一律放进 `base` 直接跑在 `sentry` 中（或由 `asl-guest-agent` 配合 `sentry`/前台 Activity 协作），不再新拆 `EmployeeType`；能挂进现有 `EmployeeType` 的直接扩展现有实现。**

---

## 一、显示与图形

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P0** | **真多头双 CRTC 扩展桌面（USB-C DP / HDMI）** | 既有 `graphics`（`KmsServer` + `asl-guest-agent` + 前台客户端） | SDK `DisplayManager`（`DISPLAY_CATEGORY_PRESENTATION`）与多路 `ASurfaceControl` Tier 1 管线（*单输出 `Presentation` 外接投屏、Tier 1 HWC 分辨率预设缩放、OLED 触控板/压感数位板伴侣、Pointer Capture 与 API 36.1 键盘捕获已落地*） | 在现有 `/dev/dri/card0` 上扩展第 2 组独立 DRM `Connector`（`DP-1`）+ `CRTC` + `Plane`，通过既有 `HOTPLUG=1` uevent 通知合成器同时驱动双屏 | 在单输出外接投屏的基础上，进一步补齐 KWin / Mutter / Sway 双屏并排扩展桌面（手机与外接屏同时渲染各自独立的 Linux 画面） | 零额外权限；需要处理双 `VsyncPresenter` 异构刷新率/DPI 调度、双输出 KMS 与客体多头布局管理 |
| **P1** | **API 36+ 图层缓冲释放回调加速** | 既有 `framework/foundation/rust/ndk` + `graphics`（[`surface_control.rs`](../../framework/foundation/rust/ndk/src/surface_control.rs)） | `libandroid.so` 公开 NDK API 36 符号 `ASurfaceTransaction_setBufferWithRelease` + `ASurfaceTransaction_OnBufferRelease`（沿用 `bindgen(API 36)` + `dlsym` 懒解析；*同属 API 36+ 的 `APerformanceHint_notifyWorkloadIncrease` 已在 [`adpf.rs`](../../framework/foundation/rust/ndk/src/adpf.rs) 落地*） | 无新增 Guest 接口（宿主内部呈现管线优化） | 在 Android 16+ 上为每个提交图层直接绑定 `OnBufferRelease(context, release_fence_fd)` 回调，替代原来通过 `OnComplete` 间接查 `getPreviousReleaseFenceFd` 的 `replaced_by_sc` / `fallback_release` 路径，更早归还 `ExternalLeasePin` 和离屏回退缓冲 | 极低风险（公开 NDK API 36 稳定契约，零静态导入，API 29–35 自动退回现有路径） |

---

## 二、输入与力反馈

> 外设附带的**传感器**（陀螺仪）、**灯光**（RGB / 玩家灯）与**电量**分别归入对应专题的独立实现 Unit，不在本节混写。

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P0** | **动态 `vinput` 热插拔与游戏手柄** | 既有 `graphics`（`vinput`）+ `sentry`（`/dev/input`） | SDK `InputManager` / `InputDevice`（`SOURCE_GAMEPAD` / `SOURCE_JOYSTICK`、输入设备热插拔监听） | 将现有 7 个静态 `evdev` 节点（`event0..6`）扩展为支持热插拔的动态 `/dev/input/event*` + `/dev/input/js*` + uevent | 与 Box64 + Wine/Proton + `/dev/ntsync` + Vulkan 形成手柄游戏闭环，支持多手柄即插即用 | 零额外权限；需将 `vinput` 从固定节点升级为动态设备注册/注销 |
| **P0** | **力反馈与触觉震动（Force Feedback）** | 既有 `graphics`（`vinput` 写回通道） | SDK `InputDevice.getVibratorManager()`（31+ 外设震动）、`VibratorManager`（31+ / API 36 触觉包络） | `evdev` `EV_FF` 写回（Rumble / 波形力反馈效果） | 为游戏手柄和机身补上触觉震动反馈，打通 Wine / SDL / Steam Input 力反馈闭环 | `VIBRATE`（普通权限）；需在 `vinput` 增加 Guest→Host 反向写回路径 |

---

## 三、传感器与定位

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P1** | **机身传感器总线（IMU / 光感 / 距离 / 气压 / 铰链角）** | `base` + `sentry`（无新 `EmployeeType`，原生多进程共享） | NDK `<android/sensor.h>`（`ASensorManager`、`ASENSOR_TYPE_HINGE_ANGLE` 30+、`HEAD_TRACKER` 33+）；SDK `SensorDirectChannel`（26+，基于 AHB/SHM 零拷贝高频环） | Linux IIO（`/sys/bus/iio/devices/iio:device*` + `/dev/iio:device*`）及/或 `net.hadess.SensorProxy`（`iio-sensor-proxy` D-Bus） | 让 Phosh / Plasma / GNOME 原生支持自动旋屏、自动亮度和折叠屏展开角感知；也可用于 ROS/SLAM 高频 IMU 采集与机身游戏体感 | 高于 200 Hz 需 `HIGH_SAMPLING_RATE_SENSORS`（31+ 普通权限）；心率等体征需 `BODY_SENSORS` |
| **P1** | **外设内置传感器（手柄陀螺仪 / 加速度计）** | 既有 `graphics`（`vinput`） | SDK `InputDevice.getSensorManager()`（31+，读取 DualSense / Switch Pro 等外设 IMU） | 随对应手柄动态暴露关联 `evdev` Motion Sensor 节点（`INPUT_PROP_ACCELEROMETER`，对齐 Linux `hid-playstation`/`hid-nintendo` 惯例） | 让 Steam Input / SDL3 / Wine 原生识别手柄陀螺仪瞄准与体感输入 | 依赖 API 31+ 且外设驱动向 Android 暴露传感器；生命周期随对应外设热插拔联动 |
| **P1** | **GNSS 定位与原始卫星观测** | `base` + `sentry`（无新 `EmployeeType`，`SentryService` 按需申请 `location` FGS 租约） | SDK `LocationManager`（位置、`addNmeaListener` NMEA-0183、`registerGnssMeasurementsCallback` 原始伪距/多普勒/载波、`GnssStatus`） | 虚拟串口 `/dev/ttyGPS0`（NMEA 流）+ `gpsd` socket + `org.freedesktop.GeoClue2` D-Bus | 地图/导航（GNOME Maps / OpenCPN / QGIS）、浏览器定位、ROS NavSat 以及 RTKLIB 专业原始伪距解算 | `ACCESS_FINE_LOCATION` + `FOREGROUND_SERVICE_LOCATION` |

---

## 四、电源与热控遥测

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P0** | **电池与供电状态（机身 + 外设）** | `base` + `sentry`（`/sys/class/power_supply`）+ `graphics`（外设电量上报） | SDK `BatteryManager`（21+，循环次数 34+）、`InputDevice.getBatteryState()`（31+ 手柄/外设电量） | `/sys/class/power_supply/{BAT0,AC,<hid-bat>}/*` + uevent | 让 `UPower` / Phosh / Plasma 状态栏立刻显示真实的机身与手柄电量及充放电状态（落地后可直接移除 [`asl-desktop-session`](../../guest/graphics/assets/bin/asl-desktop-session#L279-L291) 里隐藏电池图标的 CSS hack）；开发成本极低 | 零危险权限；电量变化靠广播 + 限频轮询 |
| **P0** | **功耗、热控与算力余量遥测** | `base` + `sentry`（`/sys/class/thermal` + `/sys/class/hwmon`） | NDK `<android/thermal.h>`（30+，阈值 35+）、`<android/system_health.h>`（CPU/GPU Headroom 36+）；SDK `SystemHealthManager`（`PowerMonitor` 硬件 ODPM 电源轨 35+）、`ActivityManager.getMemoryInfo` | `/sys/class/thermal/thermal_zone*`、`/sys/class/hwmon/*` | 让 `btop` / `MangoHud` 查看真实功耗、热节流与算力余量，辅助调优桌面与游戏负载 | 零危险权限；ODPM 电源轨与 Headroom 按 API 35+/36+ 及设备支持度渐进暴露 |

---

## 五、灯光与红外控制

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P2** | **外设灯光（手柄 RGB / 玩家指示灯）** | 既有 `graphics`（外设控制桥）+ `sentry`（`/sys/class/leds`） | SDK `InputDevice.getLightsManager()`（31+，`Light` / `LightsRequest`，单色、玩家编号灯与 RGB） | `/sys/class/leds/<device>:{rgb,player-*}/*`（Linux LED / multicolor ABI） | 让 Steam / SDL3 / 游戏控制手柄灯条颜色与玩家序号灯 | 依赖 API 31+ 及外设支持；节点生命周期随手柄热插拔创建与销毁 |
| **P2** | **机身闪光灯 LED（手电筒）** | `base` + `sentry`（`/sys/class/leds`，无新 `EmployeeType`） | SDK `CameraManager.setTorchMode`（33+ 多级亮度 `turnOnTorchWithStrengthLevel`） | `/sys/class/leds/flashlight/{brightness,max_brightness}` | Phosh 顶栏手电筒开关与亮度调节 | 零额外权限；无需开启相机预览，但占用相机时可能受系统互斥约束 |
| **P2** | **红外发射（IR Blaster）** | `base` + `sentry`（无新 `EmployeeType`） | SDK `ConsumerIrManager`（`transmit`、`getCarrierFrequencies`） | `/dev/lirc0`（Linux LIRC 发射接口） | 容器内万能遥控器与红外调试工具 | `TRANSMIT_IR`；仅限带红外发射器的设备 |

---

## 六、桌面门户与会话集成

> 本节全部属于纯 Android SDK 交互，统一由 `asl-guest-agent` ↔ `sentry`（`base`）配合前台 Activity 协作，**不拆独立 `EmployeeType`**。

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P1** | **文件选择与持久化目录共享（SAF）** | `base`（`asl-guest-agent` + `sentry` 按需挂载 + App Activity） | SDK SAF（`ACTION_OPEN_DOCUMENT` / `ACTION_OPEN_DOCUMENT_TREE` + `takePersistableUriPermission`）、`StorageManager` | `org.freedesktop.portal.FileChooser` + 授权目录挂载 | 无需全盘存储权限即可安全访问手机目录、SD 卡与 USB OTG | 需一次性用户选目录授权；依赖前台 Activity 拉起系统选择器 |
| **P1** | **链接打开与系统分享（OpenURI / Share）** | `base`（`asl-guest-agent` + App / `FileProvider`） | SDK `Intent(ACTION_VIEW / ACTION_SEND)` + `FileProvider` | `org.freedesktop.portal.OpenURI` + `xdg-open` 代理 | 让容器内的 CLI、OAuth 登录或网页链接一键调起 Android 浏览器或系统分享面板 | 零额外权限；跨容器共享文件需通过 `FileProvider` 受控暴露 |
| **P1** | **桌面通知转发（Notifications）** | `base`（`asl-guest-agent` + `sentry` 宿主通知桥） | SDK `NotificationManager` | `org.freedesktop.Notifications` D-Bus | 后台编译、下载与聊天通知直达 Android 状态栏与手表 | `POST_NOTIFICATIONS`（已有） |
| **P1** | **深浅色与外观偏好同步（Settings）** | `base`（`asl-guest-agent` + `sentry`） | SDK `UiModeManager`（夜间模式与主题变化） | `org.freedesktop.portal.Settings`（`color-scheme`） | Linux 桌面、GTK/Qt 应用与浏览器深浅色自动跟随 Android 系统 | 零额外权限 |
| **P2** | **系统打印（Print）** | `base`（`asl-guest-agent` + App Activity） | SDK `PrintManager` + `PrintDocumentAdapter` | `org.freedesktop.portal.Print` 及/或本地极简 PDF-only IPP 端点（`127.0.0.1:631`） | 平板或外接屏办公时，LibreOffice、浏览器或 PDF 阅读器按 `Ctrl+P` 即可免驱动直调 Android 打印框（支持 Mopria/Wi-Fi 打印机或存为 PDF） | 零额外权限；无需搬运完整 CUPS，只需把客体 PDF 交给 `PrintDocumentAdapter` |
| **P2** | **媒体会话控制（MPRIS ↔ `MediaSession`）** | `base`（`asl-guest-agent` + `sentry` 媒体会话桥） | SDK `MediaSession` / `MediaController` | `org.mpris.MediaPlayer2` D-Bus | 容器内 Firefox / mpv / VLC / Spotify 播放音视频时，Android 锁屏/通知栏/手表显示原生媒体卡片，蓝牙耳机/车载切歌直接控制容器播放器 | 零额外权限 |
| **P2** | **只读网络与蜂窝状态暴露** | `base`（`asl-guest-agent` + `sentry`） | SDK `ConnectivityManager`（`NetworkCapabilities`）+ `TelephonyManager` / `SatelliteManager` | 只读 `org.freedesktop.NetworkManager`、`org.freedesktop.portal.NetworkMonitor` 与 `org.freedesktop.ModemManager1` | Phosh / Plasma / GNOME 顶栏统一显示 Wi-Fi 信号格、5G/蜂窝制式、运营商、VPN 与计费状态；GLib/Qt/Flatpak 应用也能感知离线与 Captive Portal | `ACCESS_NETWORK_STATE`（已有）；蜂窝制式与运营商信息需 `READ_PHONE_STATE` |

---

## 七、安全、认证与智能卡

> 本节全部基于纯 Android SDK，且强依赖前台 Activity 弹窗或前台读卡调度，**统一归入 `base`（`sentry` / `asl-guest-agent` + 前台 Activity），不拆独立 `EmployeeType`**。

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P1** | **NFC 与安全元件智能卡（PC/SC）** | `base`（`sentry` + 前台 Activity 读卡路由） | SDK `NfcAdapter`（`enableReaderMode` → `IsoDep` / `NfcA..V` / `Mifare*` / `Ndef`、`HostApduService` HCE）+ `android.se.omapi.SEService`（SIM/eSE APDU，28+） | 标准 PC/SC 套接字 `/run/pcscd/pcscd.comm`（兼容未修改 `libpcsclite` / `opensc` / `gpg-agent` / `ykman`） | 手机贴一下 **YubiKey NFC / OpenPGP 智能卡 / PIV**，容器就能直接完成 GPG 签名、SSH 硬件认证、FIDO2 与智能卡调试 | `NFC`（普通权限）；读卡需要前台 Activity 处于前台或注册前台调度/HCE，多容器并发时按前台焦点路由 |
| **P1** | **生物识别认证（`fprintd`）** | `base`（`asl-guest-agent` + 前台 Activity） | SDK `BiometricPrompt` | `net.reactivated.Fprint`（`fprintd` D-Bus） | 容器内 `sudo` / `polkit` / 锁屏直接弹出 Android 指纹/人脸验证 | `USE_BIOMETRIC`；弹窗需关联前台 Activity |
| **P1** | **硬件私钥与安全密钥库** | `base`（`asl-guest-agent` + `sentry` 密钥代理） | SDK `AndroidKeyStore`（TEE/StrongBox 硬件密钥 + `setUserAuthenticationRequired`） | `SSH_AUTH_SOCK`（`ssh-agent`）/ PKCS#11 代理、`org.freedesktop.secrets` | 把 SSH / Git 私钥锁在 StrongBox 里、永不落地到容器文件系统，安全替代明文 keyring | 依赖 `BiometricPrompt` 触发用户确认时需前台 Activity |
| **P2** | **Passkeys / WebAuthn 凭据桥** | `base`（`asl-guest-agent` + 前台 Activity） | SDK `CredentialManager`（34+ Passkeys） | 虚拟 FIDO2/CTAP 认证器（如 `uhid`）或浏览器扩展桥 | 容器内网站与 CLI 复用 Android 系统级 Passkeys | 仅 API 34+；需关联前台 Activity，Linux 桌面侧通用 Passkey 协议栈尚在演进 |

---

## 八、网络与互联

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P1** | **mDNS / DNS-SD 局域网发现桥** | `base`（`engine` / `sentry` 网络网关 + 宿主 `NsdManager`，无新 `EmployeeType`） | SDK `android.net.nsd.NsdManager`（API 34+ 完整 DNS-SD 与 TXT/子类型）+ `WifiManager.MulticastLock` | `org.freedesktop.Avahi` D-Bus 代理或网关侧 mDNS 反射器 | 弥补 `sandbox` NAT 模式无法跨网段收发 `224.0.0.251:5353` 组播的短板：支持 `ssh host.local`、发现局域网 NAS/打印机，以及向外暴露容器服务 | `CHANGE_WIFI_MULTICAST_STATE`（普通权限）；API 37 新增 `ACCESS_LOCAL_NETWORK` 需适配 |
| **P2** | **主机级 VPN / L3 TUN 桥** | `base`（`:supervisor` 进程，**未来 `VpnService` 实现在 `:supervisor`**）+ `engine` / `sentry` | SDK `android.net.VpnService`（创建系统级 TUN FD） | 可选虚拟 `/dev/net/tun` 透传，或将容器网段路由接入宿主 | 容器内跑 Tailscale / WireGuard / OpenVPN 或代理即可接管整机流量，或者让 Android 全机无需 `-p` 端口映射就能直接访问容器 IP | 需用户授予 VPN 权限，且 Android 同时只能激活一个 `VpnService` |

---

## 九、媒体采集、硬件 DRM 与 NPU 扩展

| 优先级 | 实现 Unit | 落地归属 | Android 接口（SDK / NDK） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P1** | **NPU 缓冲与抢占管理** | 既有 `inference`（扩展 `InferenceService` 内部权重/缓存分配层） | **API 37 新 NDK**：`<android/npumanager/buffer.h>` & `buffer_fd.h`（`ANpuManager_allocAsync`、`ANpuBuffer_getFd`、`ANpuBuffer_setPriority`、抢占回调） | 无新增 Guest 接口（集成进现有 KServe v2 + `dev.asl.Shm1` 内部） | 为端侧 LLM / 大模型提供常驻 NPU 权重的统一分配、异步加载能力，并在系统内存吃紧时支持优雅抢占与恢复 | 仅 API 37+ 且依赖设备 NPU HAL 支持 |
| **P2** | **宿主录屏采集（视频）** | 既有 `camera` 或共享 `MediaProjection` 轻会话（复用 `framework/media` `AhbPoolSender`） | SDK `MediaProjectionManager` + `ImageReader` | 虚拟 V4L2 Capture（如 `/dev/video16`） | 容器内的桌面版 OBS、FFmpeg 或 WebRTC 可零拷贝直连 `CodecService`，录播或推流 Android 画面 | 需用户每次确认系统投屏弹窗 + `FOREGROUND_SERVICE_MEDIA_PROJECTION`；受保护内容（DRM / `FLAG_SECURE`）黑屏 |
| **P2** | **系统音频内录（音频）** | 共享上述 `MediaProjection` 令牌 + 既有 `audio` | SDK `AudioPlaybackCaptureConfiguration`（29+，依赖 `MediaProjection`） | PulseAudio source（`asl_host_audio`） | 与宿主录屏配合采集 Android 游戏与应用音轨 | 共享 `MediaProjection` 投屏弹窗与 FGS；应用声明 `ALLOW_CAPTURE_BY_NONE` 时静音 |
| **P2** | **硬件 DRM（`MediaDrm`）** | 独立自研播放器 CDM 桥（暂不建 `EmployeeType`） | NDK `<media/NdkMediaDrm.h>` | 自定义播放器 CDM 桥 | 自研播放器硬件解密受保护媒体流 | Widevine L1 受限于 Linux 浏览器闭源 CDM 的签名校验，只有自研播放器可用，性价比偏低 |

---

## 十、全链路性能剖析（系统级事实可用入口）

| 优先级 | 实现 Unit | 落地归属 | Android 入口（非 SDK 事实稳定） | Linux Guest 接口 | 核心场景与价值 | 权限 / 限制 / 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **P2** | **宿客联合 Perfetto 追踪** | `base` + `sentry`（套接字映射 / `ATrace` 转发，无新 `EmployeeType`） | `/dev/socket/traced_producer`（AOSP `untrusted_app_all.te` 显式允许 `untrusted_app` 连接 Perfetto 生产者共享内存通道）+ NDK `<android/trace.h>` | 映射至 `/run/perfetto/traced_producer`（或将 Guest `trace_marker` 转发至 `ATrace`） | 把容器内合成器、图形与应用事件，和宿主 Sentry、Kumquat、SurfaceFlinger、GPU、CPU 调度拼进同一条 Perfetto 纳秒级时间轴，方便定位宿客联合掉帧与延迟 | 低风险（属于 AOSP 标准架构，零售未 Root 的 Android 10–17 真机均可稳定使用） |

---

## 十一、推荐落地优先级

1. **低成本基础补齐**：优先落地 `base` + `sentry` 内的「电源与热控遥测」两个 Unit（`/sys/class/power_supply` + `/sys/class/thermal` & `hwmon`，顺带清理 Phosh 隐藏电池的 CSS hack）。
2. **游戏与多屏扩展补齐**：在既有 `graphics` 内依次落地「动态 `vinput` 与手柄 → `EV_FF` 力反馈」和「真多头双 CRTC 扩展桌面」（单输出 `Presentation` 外接投屏、OLED 触控板/数位板、压感手写笔与 Pointer Capture 已完成）；外设陀螺仪随后并入「传感器与定位」。
3. **桌面与宿主深度融合**：在 `base`（`asl-guest-agent` + `sentry`）落地「桌面门户与会话集成」核心 P1 套件（SAF `FileChooser`、`OpenURI`/`xdg-open`、通知、深浅色同步），并行推进 `NsdManager` mDNS 桥、NFC/OMAPI `pcscd` 智能卡桥与生物识别/StrongBox 私钥代理；P2 项（外设/闪光灯 LED、打印、MPRIS、录屏内录、Perfetto 联合追踪等）按需补充。
