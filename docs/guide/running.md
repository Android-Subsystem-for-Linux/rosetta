# 运行容器

[文档目录](../README.md) · [术语表](glossary.md) · [排查问题](troubleshooting.md) · [构建指南](../development/building.md)

**本页说明如何在 Android 手机上安装 Rosetta，并通过手机 App、宿主机 Docker CLI 或底层 `devtools runsc` 运行 `arm64`、`x86`、`x86_64` Linux 容器与原生 ARM64 Wine 载荷。** 除 `adb shell` 后的设备命令外，示例均在宿主机执行。

```mermaid
flowchart TB
    Env["1. 检查设备与安装 Rosetta APK"] --> Choice{"2. 选择运行方式"}
    Choice -->|"推荐"| Docker["手机 App 或宿主机 devtools docker · 按需启用 dev.asl.* 能力"]
    Choice -->|"进阶 OCI"| Runsc["3. 直接使用 devtools runsc · 自备 rootfs + config.json"]
```

---

## 1. 环境与安装

### 需要什么

| 项目 | 要求 |
|---|---|
| 设备 | arm64 Android 10.0（API 29）及以上，宿主页大小为 **4 KiB 或 16 KiB**（容器内客体虚拟页固定为 4 KiB，机制见[子页虚拟化](../subsystems/execution/subpage-virtualization.md)；64 KiB 等宿主页暂不支持）。当前已测试范围见[验收结果](../results/acceptance.md) |
| 宿主机（可选） | macOS、Linux 或 Windows（x86_64 / arm64），需 `adb`；从源码编译另需[构建环境](../development/building.md#环境) |
| 容器输入 | Docker 镜像（经 App 或 `devtools docker`）或自备 Linux rootfs 目录（经 `devtools runsc`） |

检查设备序列号与宿主页大小（最后一条须返回 `4096` 或 `16384`）：

```sh
adb devices -l
DEVICE_SERIAL=<设备序列号>
adb -s "$DEVICE_SERIAL" shell getconf PAGE_SIZE
```

### 安装与提取宿主 CLI

从仓库一键编译并安装（完整构建选项、Split APK、dexopt 与发布包详见[构建指南](../development/building.md#发布构建与-16-kib-对齐)）：

```sh
bazel run --config=local //tests/device -- install --serial "$DEVICE_SERIAL"
# 可选：按需仅装 base + 指定分包（graphics,audio,codec,camera,bluetooth,tpm,inference,inference_qnn,inference_neuropilot,devtools）
# bazel run --config=local //tests/device -- install --splits --features=graphics,audio --serial "$DEVICE_SERIAL"
adb -s "$DEVICE_SERIAL" shell am start -n com.github.asl.rosetta/.MainActivity
```

安装会重启应用并终止现有容器；首次安装后须打开一次 App 主界面以建立前台服务条件。手机端独立使用**不需要**开发者选项、ADB 或 Shizuku。

- **后台通知与运行期权限**：常驻静音通知用于维持容器与管理界面存活；首次打开界面停留 3 秒后如有未授权限会弹出总览，拒绝任一权限不阻止普通容器运行，随时可在「Rosetta 设置 → 应用权限」调整。
- **直接从手机提取跨平台宿主 CLI**：全量单包或 `split_devtools` 内置跨平台单文件 **Fat APE**（覆盖 macOS / Linux / Windows 及 x86_64 / aarch64），无需宿主机编译即可提取：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/host/devtools > devtools.new
chmod +x devtools.new && ./devtools.new runsc --version
```

提取时先写临时文件并核对完整性再替换本机 `devtools`（Windows 保存为 `devtools.exe` 并保留 `shell -T` 防止 stderr 混入）。可向 `content://com.github.asl.rosetta.devtools/help` 查询全部 Provider 路由。

---

## 2. 通过手机 App 与 Docker CLI 运行

### 在手机 App 中使用

打开 Rosetta 后，App 并行启动内置 Docker Engine 与独立 `:webui` 宿主原生管理界面并自动免密登录：

- 在「镜像」拉取镜像，在「容器」创建管理容器、查看日志与交互终端；
- 本地容器面板可直接切换显示、音频、硬件编解码与摄像头四个开关（底层写入对应 `dev.asl.*` 标签）；开启显示后点击「打开显示器」进入全屏虚拟显示页；
- 点击底部引擎状态栏「Rosetta」配置 `daemon.json` 镜像源并诊断连通性。

### 容器能力开关（`dev.asl.*` 标签）

本表为全仓**用户侧 `dev.asl.*` OCI 标签的唯一权威速查**。所有宿主硬件扩展默认关闭且零暴露，经 `docker run --label <键>=<值>` 或 Compose `labels:` 按需开启：

| 标签 | 允许值 | 容器内暴露能力与前置条件 | 专题文档 |
|---|---|---|---|
| `dev.asl.graphics` | `true` / `false` | 暴露虚拟 DRM/KMS（`/dev/dri/card0`）、`/dev/input/event0..3` 与全屏显示入口，需装 `split_graphics`；默认联动 `codec` 与 `fonts`（显式设 `false` 可关） | [图形架构](../subsystems/graphics/architecture.md) · [原生桌面](../subsystems/graphics/desktop.md) |
| `dev.asl.graphics.vulkan-driver` | `system` · `builtin:<id>` · `custom:<hex16>` · 宿主 `.so` 路径 | 配合 `dev.asl.graphics=true` 选择宿主 Vulkan 驱动（内置 `builtin:{turnip,panvk,panvk-bifrost,radv-xclipse}`；Turnip / RADV Xclipse 需 API 30+，PanVK 需 API 29+）；无效或不满足 API 下限时报错，不静默回退 | [客体渲染栈](../subsystems/graphics/rendering.md) |
| `dev.asl.audio` | `true` / `false` | 挂载 `/mnt/asl/run/pulse/native` 并注入 `PULSE_SERVER`；输出 `asl_output` 开箱可用，麦克风 `asl_input` 需 `RECORD_AUDIO` | [音频系统](../subsystems/media/audio.md) |
| `dev.asl.codec` | `true` / `false` | 按宿主硬件能力暴露 `/dev/video32` 解码与 `/dev/video33` 编码；支持无头单独开启，配合 `graphics` 自动注入 VA-API 变量 | [硬件编解码](../subsystems/media/codec.md) |
| `dev.asl.camera` | `true` / `false` | 暴露 `/dev/video0..N` V4L2 Capture；零开镜列举，`STREAMON` 时校验 `CAMERA` 权限并点亮系统绿点 | [摄像头](../subsystems/media/camera.md) |
| `dev.asl.bluetooth` | `true` / `false` | 暴露 `/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH`（BLE GATT、RFCOMM、L2CAP CoC 与 BLE 外设），需授予蓝牙权限 | [虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| `dev.asl.usb` | `true` / `false` | 暴露动态 `/dev/bus/usb/<BBB>/<DDD>`、sysfs、`/run/udev` 与热插拔 uevent；零弹窗只读列举，首次读写触发 Android 逐设备授权弹窗 | [USB 直通](../subsystems/devices/usb.md) |
| `dev.asl.tpm` | `true` / `false` | 暴露 `/dev/tpm0` 与 `/dev/tpmrm0` 软件 TPM 2.0，由 AndroidKeyStore TEE 静态加密并支持热 checkpoint/restore | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `dev.asl.tpm.name` | `1–64` 字符名 | 配合 `dev.asl.tpm=true` 绑定具名持久化 vTPM 槽位，跨 `docker rm` 保留身份 | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `dev.asl.inference` | `true` / `false` | 挂载 `grpc.sock`、可写模型仓 `/mnt/inference/models` 与只读指南，需装 `split_inference`；支持 `/dev/shm` 零拷贝 | [宿主加速推理](../subsystems/inference/overview.md) |
| `dev.asl.fonts` | `true` / `false` | 只读挂载系统与宿主字体至 `/mnt/asl/opt/fonts/` 并注入 `FONTCONFIG_FILE`（开启 `graphics` 时默认联动） | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `dev.asl.ca-certs` | `true` / `false` | 只读投影宿主机系统与用户 CA 根证书束至 `/mnt/asl/run/ssl/ca-certificates.crt` 并注入 `SSL_CERT_FILE`，支持热更新 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `dev.asl.network.bind` | 传输类型或 `iface:<名>` | 将容器出站与 DNS 绑定至指定 Android 网络（`wifi`/`cellular`/`ethernet`/`vpn`/`bluetooth`/`usb`/`iface:<名>`），离线时 fail-closed | [容器网络](../subsystems/kernel/network.md) |
| `dev.asl.allow-suid` | `true` / `false` | 允许容器内非 root 会话使用 setuid/setgid 位（如桌面容器免密 `sudo`） | [原生桌面](../subsystems/graphics/desktop.md) |

> 共享网络栈的子容器（`--network container:<id>`）不支持单独开启 `graphics`/`codec`/`camera`/`bluetooth`/`usb`/`tpm`/`inference` 或覆盖 `dev.asl.network.bind`。追求最高网络吞吐可使用 `--network host`（`hostinet` 直通），见[容器网络](../subsystems/kernel/network.md)。

### 使用 Docker CLI

在宿主机拉起隧道后，直接用标准 `docker --context asl` 与 `docker compose` 操控手机引擎：

```sh
# 1. 启动 Docker API 隧道（自动注册 asl context）
./devtools --device "$DEVICE_SERIAL" docker &

# 2. 运行 ARM64 与转译的 x86_64 容器
docker --context asl run --rm alpine uname -m
docker --context asl run --rm --platform linux/amd64 alpine uname -m

# 3. 组合硬件能力或启动仓库内置 Phosh / Plasma Mobile 原生桌面
docker --context asl build -t rosetta-phosh:trixie tests/desktop/phosh
docker --context asl run -d --name rosetta-desktop rosetta-phosh:trixie
./devtools --device "$DEVICE_SERIAL" display open rosetta-desktop

# 4. 在容器内经标准 NVIDIA Triton 客户端调用宿主 NPU 加速推理
docker --context asl run --rm --label dev.asl.inference=true python:3.12-slim sh -c '
  pip install -q "tritonclient[grpc]" && python3 -c "
import tritonclient.grpc as g
c = g.InferenceServerClient(url=\"unix:///mnt/asl/run/inference/grpc.sock\")
print(c.is_server_live(), c.get_server_metadata(as_json=True))
"'
```

---

## 3. 进阶：直接运行 OCI 与 x86 / x64

### 使用 `devtools runsc`

如需脱离 Docker Engine 直接启动自备 rootfs，将 rootfs 解包到 App 数据目录（调试包经 `run-as` 写入同一引号内命令；release 包由调用方 App 准备）：

```sh
adb -s "$DEVICE_SERIAL" push rootfs.tar /data/local/tmp/rosetta-rootfs.tar
adb -s "$DEVICE_SERIAL" shell "run-as com.github.asl.rosetta sh -c 'mkdir -p files/rootfs && tar -xf /data/local/tmp/rosetta-rootfs.tar -C files/rootfs'"
adb -s "$DEVICE_SERIAL" shell rm /data/local/tmp/rosetta-rootfs.tar
```

配置好宿主机 `bundle/config.json` 后直接运行与管理（完整子命令列表与参数契约见 [DevTools CLI 概览](../subsystems/devtools/overview.md#runsc-命令参考)）：

```sh
./devtools --device "$DEVICE_SERIAL" runsc run --bundle ./bundle demo
./devtools --device "$DEVICE_SERIAL" runsc exec demo -- /bin/ls /
./devtools --device "$DEVICE_SERIAL" runsc checkpoint --leave-running --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo
```

### 写 OCI bundle

**bundle** 位于宿主机，**rootfs** 位于 Android 设备目录；`process.args`/`cwd`/挂载 `destination` 为 guest 路径，`root.path` 与 bind `source` 为设备路径：

```json
{
  "ociVersion": "1.3.0",
  "process": {
    "args": ["/bin/sh", "-c", "uname -m; echo hello"],
    "env": ["PATH=/usr/sbin:/usr/bin:/sbin:/bin"],
    "cwd": "/"
  },
  "root": {"path": "/data/user/0/com.github.asl.rosetta/files/rootfs"},
  "mounts": [
    {"destination": "/proc", "type": "proc"},
    {"destination": "/tmp", "type": "tmpfs"},
    {"destination": "/dev", "type": "devtmpfs"}
  ]
}
```

### 运行 x86 / x86_64 与 Wine

直接拉取 `linux/386`、`linux/amd64` 镜像或放入 `i386`/`x86_64` ELF 即可自动触发 `xta64`（Box64/Box32）与 `shim` 单层翻译；未被 Box64 包装的应用私有库放进 rootfs 并按需设置 guest 路径形式的 `BOX64_LD_LIBRARY_PATH`。原生 ARM64 Wine 10/11 可直接加载 `/mnt/asl/opt/xta64/wine/asl.xtajit{64,}.dll`。能力边界详见[x86 / x64 兼容层](../subsystems/execution/x64-compat.md)与[Wine 仿真器](../subsystems/execution/wine-compat.md)。
