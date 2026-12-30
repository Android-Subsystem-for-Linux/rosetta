# 容器能力开关（`dev.asl.*` 标签字典）

[文档目录](../README.md) · [快速上手](running.md) · [进阶 CLI 与 OCI](cli-and-oci.md) · [排查问题](troubleshooting.md) · [容器引擎](../subsystems/engine/overview.md)

**本页是全仓用户侧 `dev.asl.*` OCI 容器能力标签的唯一权威参考。** 所有宿主硬件虚拟化扩展默认全部关闭、不向容器暴露；需要时通过 `docker run --label <键>=<值>`、Compose `labels:` 或 OCI `annotations` 按需开启。

| 标签 | 允许值 | 容器内暴露能力与前置条件 | 专题文档 |
|---|---|---|---|
| `dev.asl.graphics` | `true` / `false` | 暴露虚拟 DRM/KMS（`/dev/dri/card0`）、7 个 `evdev` 输入节点（`/dev/input/event0..6`）和全屏显示入口，需要已安装 `split_graphics`；开启后默认自动联动 `codec`（`AUTO`）和 `fonts`（可显式设为 `false` 关闭） | [图形架构](../subsystems/graphics/architecture.md) · [输入与外接投屏](../subsystems/graphics/input-and-external.md) |
| `dev.asl.graphics.vulkan-driver` | `system` · `builtin:<id>` · `custom:<hex16>` · 宿主 `.so` 路径 | 配合 `dev.asl.graphics=true` 选择宿主 Vulkan 驱动。内置选项 `builtin:{turnip,panvk,panvk-bifrost,radv-xclipse}` 需要已安装对应的纯原生分包 `graphics_{turnip,panvk,radv}`（Turnip / RADV 要求 API 30+，PanVK 要求 API 29+）；未装对应分包或填了无效值会直接报错，不会静默退回默认驱动 | [客体渲染栈](../subsystems/graphics/rendering.md) |
| `dev.asl.audio` | `true` / `false` | 挂载 `/mnt/asl/run/pulse/native` 并自动注入 `PULSE_SERVER`；播放输出 `asl_output` 开箱可用，麦克风录音 `asl_input` 需要授予 `RECORD_AUDIO` 权限 | [音频系统](../subsystems/media/audio.md) |
| `dev.asl.codec` | `true` / `false` | 按手机硬件实际能力暴露 `/dev/video32`（解码）和 `/dev/video33`（编码）；支持在无头容器里单独开启，配合 `graphics` 时会自动注入 VA-API 环境变量 | [硬件编解码](../subsystems/media/codec.md) |
| `dev.asl.camera` | `true` / `false` | 暴露 `/dev/video0..N` V4L2 Capture 设备；列出设备时不打开相机，真正开启视频流（`STREAMON`）时才实时校验 `CAMERA` 权限并点亮系统隐私绿点 | [摄像头](../subsystems/media/camera.md) |
| `dev.asl.bluetooth` | `true` / `false` | 暴露 `/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH`（支持 BLE GATT、RFCOMM、L2CAP CoC 与 BLE 外设），需要授予蓝牙权限 | [虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| `dev.asl.usb` | `true` / `false` | 动态暴露 `/dev/bus/usb/<BBB>/<DDD>`、sysfs、`/run/udev` 与热插拔 uevent；查看设备列表时不弹授权框，首次读写时触发逐设备系统授权弹窗 | [USB 直通](../subsystems/devices/usb.md) |
| `dev.asl.tpm` | `true` / `false` | 暴露 `/dev/tpm0` 和 `/dev/tpmrm0` 软件 TPM 2.0，由 AndroidKeyStore TEE 静态加密，并支持运行中快照（checkpoint/restore） | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `dev.asl.tpm.name` | `1–64` 字符名 | 配合 `dev.asl.tpm=true` 绑定具名持久化 vTPM 槽位，即使执行 `docker rm` 也能保留同一个 TPM 身份 | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `dev.asl.inference` | `true` / `false` | 挂载 `grpc.sock`、可写模型仓 `/mnt/inference/models` 与只读使用指南，需要已安装 `split_inference`；支持通过 `/dev/shm` 零拷贝传输张量 | [宿主加速推理](../subsystems/inference/overview.md) |
| `dev.asl.fonts` | `true` / `false` | 把 Android 系统与宿主字体以只读方式挂载到 `/mnt/asl/opt/fonts/` 并注入 `FONTCONFIG_FILE`（开启 `graphics` 时默认自动联动） | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `dev.asl.ca-certs` | `true` / `false` | 把手机的系统与用户 CA 根证书束以只读方式投影到 `/mnt/asl/run/ssl/ca-certificates.crt` 并注入 `SSL_CERT_FILE`，支持运行中热更新 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `dev.asl.network.bind` | 传输类型或 `iface:<名>` | 把容器的出站流量和 DNS 绑定到指定 Android 网络（`wifi`/`cellular`/`ethernet`/`vpn`/`bluetooth`/`usb`/`iface:<名>`）；目标网络离线时直接阻断（fail-closed） | [容器网络](../subsystems/kernel/network.md) |
| `dev.asl.allow-suid` | `true` / `false` | 允许容器内非 root 会话使用 setuid/setgid 位（例如桌面容器里的普通用户免密执行 `sudo`） | [桌面集成](../subsystems/graphics/desktop-integration.md) |

## 组合与边界说明

- **共享网络子容器（`--network container:<id>`）**：可以单独开关 `dev.asl.fonts` 和 `dev.asl.ca-certs`；但不支持单独开启 `graphics`、`codec`、`camera`、`bluetooth`、`usb`、`tpm`、`inference`，也不能覆盖主容器的 `dev.asl.network.bind`。
- **未安装可选分包时**：显式请求一个尚未安装分包的能力会直接抛出 `FeatureNotInstalledException`。唯一例外是开启 `dev.asl.graphics=true` 自动联动 `codec` 时：如果没装 `split_codec`，会按 `AUTO` 策略静默跳过。
- **追求最高网络吞吐**：如果想绕过 NAT 和虚拟网桥的开销，可以直接使用 `--network host`（通过 `hostinet` 直通宿主网络），见[容器网络](../subsystems/kernel/network.md)。
