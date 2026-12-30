# 容器能力开关（`dev.asl.*` 标签字典）

[文档目录](../README.md) · [快速上手](running.md) · [进阶 CLI 与 OCI](cli-and-oci.md) · [排查问题](troubleshooting.md) · [容器引擎](../subsystems/engine/overview.md)

**本页为全仓用户侧 `dev.asl.*` OCI 容器能力标签的唯一权威参考。** 所有宿主硬件虚拟化扩展默认关闭且零暴露，通过 `docker run --label <键>=<值>`、Compose `labels:` 或 OCI `annotations` 按需声明开启。

| 标签 | 允许值 | 容器内暴露能力与前置条件 | 专题文档 |
|---|---|---|---|
| `dev.asl.graphics` | `true` / `false` | 暴露虚拟 DRM/KMS（`/dev/dri/card0`）、7 节点 `evdev`（`/dev/input/event0..6`）与全屏显示入口，需装 `split_graphics`；默认联动 `codec`（`AUTO`）与 `fonts`（显式设 `false` 可关） | [图形架构](../subsystems/graphics/architecture.md) · [输入与外接投屏](../subsystems/graphics/input-and-external.md) |
| `dev.asl.graphics.vulkan-driver` | `system` · `builtin:<id>` · `custom:<hex16>` · 宿主 `.so` 路径 | 配合 `dev.asl.graphics=true` 选择宿主 Vulkan 驱动；内置 `builtin:{turnip,panvk,panvk-bifrost,radv-xclipse}` 需安装对应纯原生分包 `graphics_{turnip,panvk,radv}`（Turnip / RADV 需 API 30+，PanVK 需 API 29+）；未装分包或无效值直接报错，不静默回退 | [客体渲染栈](../subsystems/graphics/rendering.md) |
| `dev.asl.audio` | `true` / `false` | 挂载 `/mnt/asl/run/pulse/native` 并注入 `PULSE_SERVER`；播放 `asl_output` 开箱可用，麦克风 `asl_input` 需 `RECORD_AUDIO` | [音频系统](../subsystems/media/audio.md) |
| `dev.asl.codec` | `true` / `false` | 按宿主硬件能力暴露 `/dev/video32` 解码与 `/dev/video33` 编码；支持无头单独开启，配合 `graphics` 自动注入 VA-API 变量 | [硬件编解码](../subsystems/media/codec.md) |
| `dev.asl.camera` | `true` / `false` | 暴露 `/dev/video0..N` V4L2 Capture；零开镜列举，`STREAMON` 实时校验 `CAMERA` 权限并点亮系统绿点 | [摄像头](../subsystems/media/camera.md) |
| `dev.asl.bluetooth` | `true` / `false` | 暴露 `/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH`（BLE GATT、RFCOMM、L2CAP CoC 与 BLE 外设），需授予蓝牙权限 | [虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| `dev.asl.usb` | `true` / `false` | 暴露动态 `/dev/bus/usb/<BBB>/<DDD>`、sysfs、`/run/udev` 与热插拔 uevent；零弹窗只读列举，首次读写触发逐设备授权弹窗 | [USB 直通](../subsystems/devices/usb.md) |
| `dev.asl.tpm` | `true` / `false` | 暴露 `/dev/tpm0` 与 `/dev/tpmrm0` 软件 TPM 2.0，由 AndroidKeyStore TEE 静态加密并支持热 checkpoint/restore | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `dev.asl.tpm.name` | `1–64` 字符名 | 配合 `dev.asl.tpm=true` 绑定具名持久化 vTPM 槽位，跨 `docker rm` 保留身份 | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `dev.asl.inference` | `true` / `false` | 挂载 `grpc.sock`、可写模型仓 `/mnt/inference/models` 与只读指南，需装 `split_inference`；支持 `/dev/shm` 零拷贝 | [宿主加速推理](../subsystems/inference/overview.md) |
| `dev.asl.fonts` | `true` / `false` | 只读挂载 Android 系统与宿主字体至 `/mnt/asl/opt/fonts/` 并注入 `FONTCONFIG_FILE`（开启 `graphics` 时默认联动） | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `dev.asl.ca-certs` | `true` / `false` | 只读投影宿主机系统与用户 CA 根证书束至 `/mnt/asl/run/ssl/ca-certificates.crt` 并注入 `SSL_CERT_FILE`，支持热更新 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `dev.asl.network.bind` | 传输类型或 `iface:<名>` | 将容器出站与 DNS 绑定至指定 Android 网络（`wifi`/`cellular`/`ethernet`/`vpn`/`bluetooth`/`usb`/`iface:<名>`），离线时 fail-closed | [容器网络](../subsystems/kernel/network.md) |
| `dev.asl.allow-suid` | `true` / `false` | 允许容器内非 root 会话使用 setuid/setgid 位（如桌面容器免密 `sudo`） | [桌面集成](../subsystems/graphics/desktop-integration.md) |

## 组合与边界说明

- **共享网络子容器（`--network container:<id>`）**：允许独立开关 `dev.asl.fonts` 与 `dev.asl.ca-certs`；不支持单独开启 `graphics`/`codec`/`camera`/`bluetooth`/`usb`/`tpm`/`inference` 或覆盖 `dev.asl.network.bind`。
- **缺装可选分包**：请求未安装 Split 的显式能力直接抛出 `FeatureNotInstalledException`；开启 `dev.asl.graphics=true` 联动 `codec` 时，缺装 `split_codec` 按 `AUTO` 静默跳过。
- **最高网络吞吐**：需要绕过 NAT / 网桥开销时可使用 `--network host`（`hostinet` 直通），见[容器网络](../subsystems/kernel/network.md)。
