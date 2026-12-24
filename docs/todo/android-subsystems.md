# 潜在可封装 Android 子系统清单（SDK / NDK 与事实可用接口）

基于当前仓库已锁定的构建基线（`minSdk 29` / `compileSdk 37.2` / `NDK 30`，见 [`android_versions.bzl`](../../bazel/toolchains/android_versions.bzl)）及已落地的 10 类角色（核心执行与容器引擎、单屏 DRM/KMS + 基础 4 节点 `evdev` + IME/剪贴板、PulseAudio/Oboe 全双工音频、V4L2/VA-API 硬编解码、CameraX 摄像头、公开 SDK 蓝牙、vTPM 2.0、KServe v2 + ORT/QNN/NeuroPilot 推理，见 [`overview.md`](../architecture/overview.md)），梳理后续值得向 Linux Guest 封装的 Android 子系统。

---

## 一、公开 Android SDK / NDK 可封装子系统（未 Root 普通 App UID）

> 优先级说明：**P0** = 补齐现有桌面/游戏/开发短板或解锁完整 Linux 生态；**P1** = 强增强/专业场景刚需；**P2** = 垂直、锦上添花或前沿能力。

| 优先级 | 子系统 | Android API（SDK / NDK & API 级别） | 建议映射的标准 Linux Guest 接口 | 核心 Guest 场景与对 ASL 的价值 | 权限 / FGS / 主要限制 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **P0** | **电池、功耗与热控遥测** | SDK `BatteryManager`（21+，循环次数 34+）、`SystemHealthManager`（`PowerMonitor` 硬件 ODPM 电源轨 35+）、`ActivityManager.getMemoryInfo`；NDK `<android/thermal.h>`（30+，阈值 35+）、`<android/system_health.h>`（CPU/GPU Headroom 36+） | `/sys/class/power_supply/{BAT0,AC}/*` + uevent、`/sys/class/thermal/thermal_zone*`、`/sys/class/hwmon/*` | `UPower` / Phosh / Plasma 状态栏立刻显示真实电量与充放电（可直接移除 [`asl-desktop-session`](../../guest/graphics/assets/bin/asl-desktop-session#L279-L291) 隐藏电池图标的 CSS hack）；`btop`/`MangoHud` 看功耗与热节流；开发成本极低 | 零危险权限；电量变化靠广播+限频轮询 |
| **P0** | **游戏手柄、力反馈、压感手写笔与 FPS 锁鼠标** | SDK `InputManager` / `InputDevice`（`SOURCE_GAMEPAD`/`JOYSTICK`/`STYLUS`）、API 31+ `InputDevice.getVibratorManager()` / `getLightsManager()` / `getSensorManager()` / `getBatteryState()`、`VibratorManager`（31+/36 包络）、`View.requestPointerCapture()`（26+） | 扩展现有 `vinput`：动态 `/dev/input/event4..N`（手柄 + `EV_FF` 力反馈 + 陀螺仪）+ `/dev/input/js*`；专用 `asl-stylus`（压感/倾斜 X·Y/悬停/橡皮擦/笔键）；相对指针锁定直通 `zwp_pointer_constraints_v1` | 与 ASL 已重投的 Box64 + Wine/Proton + `/dev/ntsync` + Vulkan 形成完整游戏闭环（手柄+震动+陀螺仪瞄准+FPS 鼠标不撞边）；Krita / GIMP / Xournal++ 获得真压感倾斜笔 | `VIBRATE`（普通权限）；需把现有 4 静态节点扩展为支持热插拔与 `EV_FF` 写回 |
| **P0** | **USB 原始设备直通** | 控制面走公开 SDK `UsbManager.requestPermission` / `openDevice` / `getRawDescriptors()`（12+）；数据面直接消费 `UsbDeviceConnection.getFileDescriptor()` 返回的真实内核 `usbdevfs` FD，在原生侧发 `USBDEVFS_{SUBMITURB,REAPURB,CONTROL,BULK,IOCTL}`（`libusb` 官方 Android 方案，避免 Java `UsbRequest` 限制与拷贝） | `/dev/bus/usb/<bus>/<dev>`（`189:*`）+ `/sys/bus/usb/devices/*` + `/run/udev/data/c189:*` + 热插拔 uevent | 未修改 `libusb` 生态全打通：容器内跑 `adb`/`fastboot`、`OpenOCD`/`ST-Link`/`J-Link`、`RTL-SDR`/`HackRF`、`gphoto2`、`SANE` 扫描仪、USB YubiKey（`pcscd`/`ccid`）、`dfu-util`；异步 USB 2.0/3.0（含 Bulk/Isochronous）完整支持 | 需系统弹窗逐设备授权；部分系统占用类（如 U 盘/音频）`USBDEVFS_DISCONNECT` 解绑内核驱动可能因 OEM SELinux 返回 `EACCES`；后台建议 `connectedDevice` FGS |
| **P0** | **多显示器 / 外接屏（USB-C DP / HDMI）** | SDK `DisplayManager`（`DISPLAY_CATEGORY_PRESENTATION`）、`Presentation` / `setLaunchDisplayId`、API 36+ `DisplayTopology`；复用现有 `ASurfaceControl` Tier 1 管线 | 现有 `/dev/dri/card0`（`KmsServer`）新增第 2 组 DRM `Connector`（`DP-1`）+ `CRTC` + `Plane`，经既有 `HOTPLUG=1` uevent 通知合成器 | 插上 USB-C 扩展坞后，KWin / Mutter / Sway 直接多屏扩展或外接 4K 独占桌面，手机屏可充当触控板/副屏 | 零额外权限；需处理主副屏 DPI/刷新率异构与窗口生命周期 |
| **P1** | **桌面门户核心套件（文件共享 / 打开分享 / 通知 / 深浅色）** | SDK SAF（`ACTION_OPEN_DOCUMENT[_TREE]`）/`StorageManager`、`Intent(ACTION_VIEW/SEND)` + `FileProvider`、`NotificationManager`、`UiModeManager` | `org.freedesktop.portal.{FileChooser,OpenURI,Settings}`、`xdg-open` 代理、`org.freedesktop.Notifications` | 解决容器与宿主互通痛点：无需全盘权限安全挂载手机目录/SD 卡/USB OTG；容器内 CLI/OAuth/链接一键调起 Android 浏览器或系统分享；后台编译/下载通知直达状态栏与手表；深浅色自动跟随系统 | `POST_NOTIFICATIONS`（已有）；SAF 需一次性用户选目录并 `takePersistableUriPermission`；可做进 `asl-guest-agent` |
| **P1** | **系统与用户 CA 根证书同步** | SDK `KeyStore.getInstance("AndroidCAStore")`（同时覆盖系统根证书与用户手动安装的企业/代理根证书） | 合成只读 PEM 证书束挂载至 `/mnt/asl/run/ssl/ca-certificates.crt` + `SSL_CERT_FILE` | 宿主配置公司代理/VPN/抓包根证书时，容器内 `curl`/`git`/`apt`/`pip` 自动信任无报错 | 零权限；需监听 `ACTION_TRUST_STORE_CHANGED` |
| **P1** | **传感器总线（IMU / 光感 / 距离 / 气压 / 铰链角）** | NDK `<android/sensor.h>`（`ASensorManager`、`ASENSOR_TYPE_HINGE_ANGLE` 30+、`HEAD_TRACKER` 33+）；SDK `SensorDirectChannel`（26+，基于 AHB/SHM 零拷贝高频环） | Linux IIO（`/sys/bus/iio/devices/iio:device*` + `/dev/iio:device*`）及/或 `net.hadess.SensorProxy`（`iio-sensor-proxy` D-Bus） | Phosh / Plasma / GNOME 原生自动旋屏、自动亮度、折叠屏展开角感知；ROS/SLAM 高频 IMU 采集；游戏体感 | 高于 200 Hz 需 `HIGH_SAMPLING_RATE_SENSORS`（31+ 普通权限）；心率等体征需 `BODY_SENSORS` |
| **P1** | **NFC 与安全元件（Smart Card / PC/SC）** | SDK `NfcAdapter`（`enableReaderMode` → `IsoDep`/`NfcA..V`/`Mifare*`/`Ndef`、`HostApduService` HCE）+ `android.se.omapi.SEService`（SIM/eSE APDU，28+） | 标准 PC/SC 套接字 `/run/pcscd/pcscd.comm`（兼容未修改 `libpcsclite`/`opensc`/`gpg-agent`/`ykman`） | 手机贴一下 **YubiKey NFC / OpenPGP 智能卡 / PIV**，容器直接完成 GPG 签名、SSH 硬件认证、FIDO2 与智能卡调试 | `NFC`（普通权限）；前台 Activity 需处于前台或注册前台调度/HCE 才能读卡 |
| **P1** | **GNSS 定位与原始卫星观测** | SDK `LocationManager`（位置、`addNmeaListener` NMEA-0183、`registerGnssMeasurementsCallback` 原始伪距/多普勒/载波、`GnssStatus`） | 虚拟串口 `/dev/ttyGPS0`（NMEA 流）+ `gpsd` socket + `org.freedesktop.GeoClue2` D-Bus | 地图/导航软件（GNOME Maps/OpenCPN/QGIS）、浏览器定位、ROS NavSat、RTKLIB 专业原始伪距解算 | `ACCESS_FINE_LOCATION` + `FOREGROUND_SERVICE_LOCATION` |
| **P1** | **mDNS / DNS-SD 局域网发现桥** | SDK `android.net.nsd.NsdManager`（API 34+ 完整 DNS-SD 与 TXT/子类型支持）+ `WifiManager.MulticastLock` | `org.freedesktop.Avahi` D-Bus 代理或网关侧 mDNS 反射器 | 弥补 `sandbox` NAT 模式无法跨网段收发 `224.0.0.251:5353` 组播的缺陷：`ssh host.local`、局域网 NAS/打印机发现及向外暴露容器服务 | `CHANGE_WIFI_MULTICAST_STATE`（普通权限）；API 37 新增 `ACCESS_LOCAL_NETWORK` 需适配 |
| **P1** | **生物识别、硬件私钥与 Passkeys** | SDK `BiometricPrompt` + `AndroidKeyStore`（TEE/StrongBox 硬件密钥 + `setUserAuthenticationRequired`）+ `CredentialManager`（34+ Passkeys） | `fprintd` D-Bus（`net.reactivated.Fprint`）、`SSH_AUTH_SOCK`（`ssh-agent`）/ PKCS#11 代理、`org.freedesktop.secrets` | 容器内 `sudo`/`polkit`/锁屏直接弹 Android 指纹/人脸；SSH/Git 私钥锁在 StrongBox 永不落地容器；安全替代明文 keyring | `USE_BIOMETRIC`；弹窗需关联前台 Activity |
| **P1** | **NPU 缓冲与抢占管理（扩展 `InferenceRole`）** | **API 37 新 NDK**：`<android/npumanager/buffer.h>` & `buffer_fd.h`（`ANpuManager_allocAsync`、`ANpuBuffer_getFd`、`ANpuBuffer_setPriority`、抢占回调） | 集成进现有 `InferenceRole`（KServe v2 + `dev.asl.Shm1`）内部权重/缓存分配层 | 端侧 LLM / 大模型 NPU 权重常驻内存的统一分配、异步加载与系统内存压力下的优雅抢占恢复 | 仅 API 37+ 且依赖设备 NPU HAL 支持 |
| **P2** | **系统打印（`PrintManager` ↔ Portal / 轻量 IPP）** | SDK `PrintManager` + `PrintDocumentAdapter` | `org.freedesktop.portal.Print` 及/或本地极简 PDF-only IPP 端点（`127.0.0.1:631`） | 平板/外接屏办公场景下，LibreOffice / 浏览器 / PDF 阅读器按 `Ctrl+P` 免驱动直调 Android 系统打印框（支持局域网 Mopria/Wi-Fi 打印机或一键存 PDF 到手机） | 零额外权限；无需搬运完整 CUPS，仅需把客体 PDF 交给 `PrintDocumentAdapter` |
| **P2** | **媒体会话控制（MPRIS ↔ `MediaSession`）** | SDK `MediaSession` / `MediaController` | `org.mpris.MediaPlayer2` D-Bus（在 `asl-guest-agent` 内桥接） | 容器内 Firefox / mpv / VLC / Spotify 播放音视频时，Android 锁屏/通知栏/手表显示原生媒体卡片，且蓝牙耳机/车载敲击暂停与切歌直接控制容器播放器（不再误唤手机本地音乐 App） | 零额外权限 |
| **P2** | **宿主录屏与系统音频内录** | SDK `MediaProjectionManager` + `AudioPlaybackCaptureConfiguration`（29+）+ `ImageReader`（复用 `framework/media` `AhbPoolSender`） | 虚拟 V4L2 Capture（如 `/dev/video16`）+ PulseAudio source（`asl_host_audio`） | 容器内运行桌面版 OBS / FFmpeg / WebRTC 零拷贝直连 `CodecRole` 录播或推流 Android 画面与游戏音轨 | 需用户每次确认系统投屏弹窗 + `FOREGROUND_SERVICE_MEDIA_PROJECTION`；受保护内容（DRM/`FLAG_SECURE`）黑屏 |
| **P2** | **主机级 VPN / L3 TUN 桥** | SDK `android.net.VpnService`（创建系统级 TUN FD；**备注：未来 `VpnService` 实现在 `:boss` 进程**） | 可选虚拟 `/dev/net/tun` 透传或将容器网段路由接入宿主 | 容器内跑 Tailscale / WireGuard / OpenVPN / 代理接管整机流量，或让 Android 全机免 `-p` 映射直访容器 IP | 需用户授予 VPN 权限且 Android 同时只能激活一个 `VpnService` |
| **P2** | **只读网络与蜂窝状态暴露（NetworkManager / ModemManager1 / NetworkMonitor）** | SDK `ConnectivityManager`（`NetworkCapabilities`）+ `TelephonyManager`/`SatelliteManager` | 只读 `org.freedesktop.NetworkManager`、`org.freedesktop.portal.NetworkMonitor` 与 `org.freedesktop.ModemManager1`（在 `asl-guest-agent` 内统一桥接） | Phosh / Plasma / GNOME 顶栏统一显示 Wi-Fi 信号格、5G/蜂窝制式与运营商、VPN 与计费网络状态；GLib/Qt/Flatpak 应用自动感知离线与 Captive Portal | `ACCESS_NETWORK_STATE`（已有）；蜂窝制式/运营商信息需 `READ_PHONE_STATE` |
| **P2** | **闪光灯 LED、红外发射与硬件 DRM** | `CameraManager.setTorchMode`（33+ 多级亮度）；`ConsumerIrManager`（`TRANSMIT_IR`）；NDK `<media/NdkMediaDrm.h>` | `/sys/class/leds/flashlight/*`、`/dev/lirc0`、自定义播放器 CDM 桥 | Phosh 顶栏手电筒、万能遥控器；**注**：Widevine L1 受限于 Linux 浏览器闭源 CDM 签名校验，仅自研播放器可用，性价比偏低 | `TRANSMIT_IR`；手电筒无须开相机预览 |

---

## 二、非公开 / 系统级事实可用接口（未 Root 普通 App UID）

这类接口不在常规 App SDK 文档中，但在零售未 Root 的 Android 10–17 上对普通 `untrusted_app` 稳定开放，适合用于宿主底层增强与宿客联合性能剖析。

| 优先级 | 类别 | 入口 | 底层可行性依据 | 对 ASL / Guest 的价值 | 风险 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **P1** | **私有 NDK / 运行期高 API 符号（`dlsym`）** | `libnativewindow.so` 的 **`AHardwareBuffer_createFromHandle`**、`ANativeWindow_query`；`libc.so` 的 `__system_property_read_callback`；运行期 `dlsym` 解析高 API 符号（如 API 36 **`ASurfaceTransaction_setOnBufferRelease`**） | 库本身已在 App 默认 namespace 中，沿用仓库 [`ahb.rs`](../../framework/ndk/src/ahb.rs) 用 `AHardwareBuffer_getNativeHandle` 的同一模式 | 1. API 36+ 用 `OnBufferRelease` 替代 `OnComplete` 进一步缩短显存帧缓冲归还延迟<br>2. 外部 DMA-BUF/Turnip 缓冲反向包装为 `AHardwareBuffer` 直送 `ASurfaceControl` 扫描输出<br>3. 精准探测 SoC/显示/厂商特性 | **低–中**（`OnBufferRelease` 为公开 API 36 符号，零风险；`createFromHandle` 属稳定私有 ABI，需配结构版本校验） |
| **P2** | **系统级全链路追踪套接字（Perfetto）** | **`/dev/socket/traced_producer`**（配合 NDK `<android/trace.h>`） | AOSP `untrusted_app_all.te` 显式允许 `untrusted_app` 连接 Perfetto `traced` 生产者共享内存通道 | 直接映射到容器 `/run/perfetto/traced_producer`（或把 Guest `trace_marker` 转发至 `ATrace`），把容器内合成器/图形/应用事件与宿主 Sentry / Kumquat / SurfaceFlinger / GPU / CPU 调度拼进同一条 Perfetto 纳秒级时间轴，便于排查宿客联合掉帧与延迟 | **低**（AOSP 标准架构，Android 10–17 稳定可用） |

---

## 三、推荐落地优先级

1. **低成本基础补齐**：`/sys/class/power_supply` + `/sys/class/thermal`（清理 Phosh 隐藏电池 hack）及 CA 根证书只读投影。
2. **游戏与创意桌面补完**：扩展 `vinput` 支持手柄 / `EV_FF` 力反馈 / 陀螺仪、`requestPointerCapture()` 鼠标锁定、压感倾斜手写笔，以及 `KmsServer` 外接多屏第二 DRM `Connector`。
3. **通用硬件外设直通**：`UsbManager` 授权 + `getFileDescriptor()` 原始 `usbdevfs` FD → `/dev/bus/usb/*`（打通完整 `libusb` 生态）。
4. **桌面与宿主深度融合**：在 `asl-guest-agent` 补齐桌面门户核心套件（SAF 文件/目录共享、`xdg-open`/分享、通知转发、深浅色同步）、`NsdManager` mDNS 桥与 NFC/OMAPI `pcscd` 智能卡桥；按需补充 P2 打印、MPRIS 与 Perfetto 宿客联合追踪。
