# 运行容器

[文档目录](../README.md) · [术语](glossary.md) · [排查问题](troubleshooting.md)

本页带你从源码构建调试 APK，并通过手机 App、主机 Docker CLI 或底层 `devtools runsc` 运行 `arm64`、`x86` 与 `x86_64` Linux 容器。容器可按需开启桌面图形、音频、硬编解码、摄像头、蓝牙、USB 原始设备直通、虚拟 TPM 2.0 与 KServe v2 加速推理。除 `adb shell` 后的设备命令外，示例均在**宿主机仓库根目录**执行。

```mermaid
flowchart TB
    Build["1. 环境与安装<br/>检查设备 · 安装 Rosetta APK"] --> Choice{"2. 选择运行方式"}
    Choice -->|"推荐"| Docker["手机 App 或主机 devtools docker<br/>拉取镜像 · 按需启用 dev.asl.* 能力"]
    Choice -->|"进阶 OCI"| Runsc["3. 直接使用 devtools runsc<br/>准备 rootfs + config.json"]
```

## 1. 环境与安装

### 需要什么

| 项目 | 要求 |
|---|---|
| 设备 | arm64 Android 10.0（API 29）以上，宿主页大小为 4 KiB 或 16 KiB（容器内客体虚拟页固定为 4 KiB）。支持环境与已测试范围不同，见[验收结果](../results/acceptance.md) |
| 宿主机 | macOS、Linux 或 Windows（x86_64 / arm64），已安装 `adb`；源码构建另需[构建工具链](../development/building.md#环境) |
| 程序输入 | Docker 镜像（经手机 App 或 `devtools docker`）或自备 Linux rootfs 目录（经 `devtools runsc`） |

先选择设备并检查页大小：

```sh
adb devices -l
DEVICE_SERIAL=<设备序列号>
adb -s "$DEVICE_SERIAL" shell getconf PAGE_SIZE
```

最后一条须返回 `4096` 或 `16384`；支持 4 KiB 与 16 KiB 宿主页内核（容器内客体页大小恒为 4 KiB），64 KiB 等其他宿主页暂不支持。

`DEVICE_SERIAL` 是本页示例的 shell 变量；每次 `devtools` 调用显式传入 `--device`，无需修改环境变量。设备选择规则见 [DevTools CLI 概览](../subsystems/devtools/overview.md#runsc-命令参考)。

### 构建与安装

首次获取源码时带上子模块；已有源码可跳过前两条：

```sh
git clone --recursive <仓库地址>
cd rosetta
bazel run --config=local //tests/device -- install --serial "$DEVICE_SERIAL"
# 或按需安装 Split APK（仅 base，或指定可选扩展：graphics,audio,codec,camera,bluetooth,tpm,inference,inference_qnn,inference_neuropilot,devtools）
# bazel run --config=local //tests/device -- install --splits --features=graphics,audio --serial "$DEVICE_SERIAL"
adb -s "$DEVICE_SERIAL" shell cmd package compile -m speed -f com.github.asl.rosetta
adb -s "$DEVICE_SERIAL" shell am start -n com.github.asl.rosetta/.MainActivity
bazel build //devtools/python/cli:devtools
devtools=bazel-bin/devtools/python/cli/devtools
```

安装会重启应用并终止现有容器，操作前先确认没有运行中的工作。首次安装后需打开一次 App，使设备满足正常启动前台服务的条件。

| 事项 | 说明 |
|---|---|
| 后台运行通知 | 维持 Linux 容器与内置管理界面所需的前台服务；点击返回管理页面，默认静音、无振动且不显示桌面角标，通知存在不代表具体容器已就绪 |
| 运行期权限总览 | 首次打开界面并停留 3 秒后，若有未授予权限会弹出状态总览；所有授权与撤销由 Android 系统处理，可随时从「Rosetta 设置 → 应用权限」重开，拒绝任一权限不阻止普通容器运行 |
| `devtools` 宿主 CLI | 在宿主机通过 adb 连接设备，无需推送到手机；`docker` 接通本机 Docker CLI，`runsc` 运行底层 OCI 容器，`display` 远程开关全屏显示页 |
| 升级与 dexopt | `cmd package compile` 请求系统预编译字节码，实际效果取决于 ROM 与包类型，见[构建说明](../development/building.md#发布构建与-16-kb-对齐)；版本升级不提供数据迁移，清空重装见[设备规则](../testing/overview.md#设备规则) |

### 直接下载宿主 CLI

不构建仓库也能从设备提取同版本的 `devtools`（需安装全量单包或 `split_devtools`）。APK 中的 `assets/host/devtools` 是跨平台单一 Fat APE 可执行文件，同时支持 macOS、Linux、Windows 及 x86_64、aarch64：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/host/devtools > devtools.new
chmod +x devtools.new && ./devtools.new runsc --version
```

`content read` 的退出码与非空输出都不能保证传输完整，先写临时文件并核对长度或 SHA-256 后再替换本机 `devtools`。Windows 保存为 `devtools.exe`，并用 `cmd.exe /d /c "adb ... > devtools.exe"` 重定向，同时保留 `shell -T` 防止 stderr 混入文件。资产组织方式见[宿主工具资产](../subsystems/kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)。

可直接向设备查询 Provider 路由（`/host/devtools`、`/attach/<port>/<token>` 与 `/help`）用法：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/help
```

## 2. 在手机 App 与主机 Docker CLI 中运行

### 在手机 App 中使用

打开 Rosetta 后，App 并行连接内置 `engine` Employee 与独立 `:webui` 服务（`libasl.webui.so`），经同 UID Binder 免密签发本地会话并直开管理界面：

- 在「镜像」中拉取镜像，在「容器」中创建并管理容器，查看状态、日志与交互终端；
- 本地容器面板可直接切换显示、音频、硬件编解码与摄像头四个开关，底层写入对应的 `dev.asl.*` 标签；启用显示后点击「打开显示器」进入全屏虚拟显示页，退出后返回同一仪表盘；
- 点击底部引擎状态栏的「Rosetta」可查看本机引擎信息、配置 `daemon.json` 镜像源并诊断连通性。

### 容器能力开关（`dev.asl.*` 标签）

通过 `docker run --label <键>=<值>` 或 Compose `labels:` 可按需开启宿主虚拟化能力；未声明时默认关闭且不暴露对应设备节点或权限：

| 标签 | 允许值 | 容器内暴露能力与前置条件 | 专题文档 |
|---|---|---|---|
| `dev.asl.graphics` | `true` / `false` | 暴露虚拟 DRM/KMS、`/dev/input/event0..3` 与全屏显示入口，需装 `split_graphics`；默认联动硬编解码与字体共享，除非显式设 `false` | [图形架构](../subsystems/graphics/architecture.md) · [原生桌面](../subsystems/graphics/desktop.md) |
| `dev.asl.graphics.vulkan-driver` | `system`、`builtin:<id>`、`custom:<hex16>` 或宿主 `.so` 绝对路径 | 配合 `dev.asl.graphics=true` 选择宿主 Vulkan 驱动（内置 `builtin:{turnip,panvk,panvk-bifrost,radv-xclipse}`，Turnip 与 RADV Xclipse 需 Android 11 / API 30+，PanVK 需 API 29+）；无效或不满足 API 下限时报错，不静默回落 | [渲染栈](../subsystems/graphics/rendering.md#硬件-vulkan-与-wsi) |
| `dev.asl.audio` | `true` / `false` | 挂载 `/mnt/asl/run/pulse/native` 并注入 `PULSE_SERVER`；输出 `asl_output` 开箱可用，麦克风 `asl_input` 需 `RECORD_AUDIO` | [音频子系统](../subsystems/media/audio.md) |
| `dev.asl.codec` | `true` / `false` | 按宿主硬件能力暴露 `/dev/video32` 硬解与 `/dev/video33` 硬编；可无头单独启用，配合显示时自动注入 VA-API 环境变量 | [硬件视频编解码](../subsystems/media/codec.md) |
| `dev.asl.camera` | `true` / `false` | 暴露 `/dev/video0..N` V4L2 Capture 虚拟摄像头；零开镜列举，`STREAMON` 时校验 `CAMERA` 权限并点亮系统绿点 | [摄像头子系统](../subsystems/media/camera.md) |
| `dev.asl.bluetooth` | `true` / `false` | 暴露 `/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH`（BLE 扫描/GATT、RFCOMM、L2CAP CoC 与 BLE 外设），需授予蓝牙权限 | [虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| `dev.asl.usb` | `true` / `false` | 暴露动态 `/dev/bus/usb/<BBB>/<DDD>`、`/sys/bus/usb/devices/*`、`/run/udev` 与 uevent 热插拔；零弹窗列举，首次读写打开按设备触发 Android 系统授权弹窗 | [USB 原始设备直通](../subsystems/devices/usb.md) |
| `dev.asl.tpm` | `true` / `false` | 暴露 `/dev/tpm0` 与 `/dev/tpmrm0` 软件 TPM 2.0，由 AndroidKeyStore 硬件 TEE 静态加密并支持热 checkpoint/restore | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `dev.asl.tpm.name` | `1–64` 字符名 | 配合 `dev.asl.tpm=true` 绑定具名持久化 vTPM 槽位，跨 `docker rm` 保留身份 | [虚拟 TPM 2.0](../subsystems/devices/tpm.md#oci-注解与开关) |
| `dev.asl.inference` | `true` / `false` | 挂载 `grpc.sock`、可写模型仓 `/mnt/inference/models` 与只读指南，需装 `split_inference`；支持 `/dev/shm` 零拷贝 | [宿主加速推理](../subsystems/inference/overview.md) |
| `dev.asl.fonts` | `true` / `false` | 只读挂载系统与宿主字体至 `/mnt/asl/opt/fonts/` 并注入 `FONTCONFIG_FILE`；开启 `dev.asl.graphics=true` 时默认联动，允许子容器独立开关 | [系统与宿主字体只读共享](../subsystems/kernel/assets-and-rootfs.md#系统与宿主字体只读共享) |
| `dev.asl.ca-certs` | `true` / `false` | 只读投影宿主机 Android 系统与用户 CA 根证书束至 `/mnt/asl/run/ssl/ca-certificates.crt` 并注入 `SSL_CERT_FILE`；支持原子热更新、子容器独立开关与 checkpoint/restore | [系统与用户 CA 根证书只读同步](../subsystems/kernel/assets-and-rootfs.md#系统与用户-ca-根证书只读同步) |
| `dev.asl.network.bind` | 传输类型或 `iface:<名>` | 将容器出站流量与 DNS 绑定到指定 Android 网络（`wifi`/`cellular`/`ethernet`/`vpn`/`bluetooth`/`usb`/`iface:<接口名>`），目标离线时 fail-closed | [多网络路由绑定](../subsystems/kernel/network.md#多网络路由绑定devaslnetworkbind) |
| `dev.asl.allow-suid` | `true` / `false` | 允许容器内非 root 会话使用 setuid/setgid 位（如桌面容器内免密 `sudo`） | [原生桌面](../subsystems/graphics/desktop.md#桌面启动脚本) |

> 共享网络栈的子容器（`--network container:<id>`）不支持单独开启 `graphics`、`codec`、`camera`、`bluetooth`、`usb`、`tpm`、`inference` 或覆盖 `dev.asl.network.bind`。需要接近原生吞吐的容器网络可使用标准 `--network host`（经 `hostinet` 直通宿主内核网络栈），见[容器网络](../subsystems/kernel/network.md#宿主直通模式host)。

### 使用 Docker CLI

大多数场景可在宿主机上直接通过标准 Docker CLI 与 Compose 操作手机上的引擎：

```sh
# 1. 启动 Docker API 隧道（保持前台或在后台运行，自动创建 asl context）
"$devtools" --device "$DEVICE_SERIAL" docker &

# 2. 运行标准 Linux 容器（支持 linux/arm64、linux/amd64 与 linux/386）
docker --context asl run --rm alpine uname -m

# 3. 按需组合显示、音频、摄像头、蓝牙或虚拟 TPM
docker --context asl run -d --name desktop \
  --label dev.asl.graphics=true \
  --label dev.asl.audio=true \
  --label dev.asl.camera=true \
  ubuntu:24.04 sleep infinity

# 4. 使用仓库内置 Phosh 移动桌面 Dockerfile 构建并运行开箱即用的图形桌面
docker --context asl build -t rosetta-phosh:trixie tests/desktop/phosh
docker --context asl run -d --name rosetta-desktop rosetta-phosh:trixie

# 5. 开启 KServe v2 / Triton 宿主加速推理（容器内直接使用原版 tritonclient[grpc]）
docker --context asl run --rm --label dev.asl.inference=true python:3.12-slim sh -c '
  pip install -q "tritonclient[grpc]" numpy && python3 -c "
import numpy as np, tritonclient.grpc as grpcclient
client = grpcclient.InferenceServerClient(url=\"unix:///mnt/asl/run/inference/grpc.sock\")
print(\"live:\", client.is_server_live(), \"meta:\", client.get_server_metadata(as_json=True))
"
'
```

仓库内置的 `tests/desktop/{phosh,plasma-mobile}/Dockerfile` 已配置显示、音频与 `allow-suid` 标签及启动脚本。容器启动后，可在 App 容器列表点击「打开显示器」进入全屏桌面，或在宿主机用 `"$devtools" --device "$DEVICE_SERIAL" display open <容器 ID>` / `close` 远程控制，详见[原生桌面](../subsystems/graphics/desktop.md)与[容器引擎](../subsystems/engine/overview.md#docker-api)。

## 3. 进阶：直接使用 `devtools runsc`

如需脱离 Docker Engine 直接运行自备 Linux rootfs 与 OCI bundle，可使用 `devtools runsc`。

### 准备 rootfs

rootfs 是普通目录，不是 APK 运行资源，也不是 OCI 配置。以下示例假定宿主机上的 `rootfs.tar` 解包后直接得到 `bin/`、`lib/` 等内容，而不是多包一层目录。

```sh
adb -s "$DEVICE_SERIAL" push rootfs.tar /data/local/tmp/rosetta-rootfs.tar
adb -s "$DEVICE_SERIAL" shell "run-as com.github.asl.rosetta sh -c 'mkdir -p files/rootfs && tar -xf /data/local/tmp/rosetta-rootfs.tar -C files/rootfs'"
adb -s "$DEVICE_SERIAL" shell rm /data/local/tmp/rosetta-rootfs.tar
```

`run-as` 使文件由调试 App 的身份写入。完整的设备端命令要放在同一个引号内，避免 `&&` 后面的部分换成其他身份执行。release 包不能使用 `run-as`，其文件由调用方 App 准备。

框架不会自动安装或修补 rootfs 中的软件。文件属性如何呈现为 Linux 的 UID/GID，见 [decorfs 所有权与权限](../subsystems/decorfs/overview.md#所有权权限扩展属性与-inode-生命周期)。

### 写 OCI bundle

**bundle** 是宿主机上的配置目录；**rootfs** 是设备上的程序目录。先创建 `bundle/`，在其中保存以下 `config.json`：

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

```mermaid
flowchart TB
    Bundle["宿主机：bundle/config.json"] --> Root["root.path：Android 设备上的 rootfs 目录"]
    Bundle --> Args["process.args：容器内启动命令（如 /bin/sh）"]
    Root & Args --> Guest["guest 容器内看到的 / 根目录与初始进程"]
```

示例路径假定 App 位于 Android 主用户（user 0）；其他 Android 用户应填写实际 App 数据目录。`process.args`、`cwd` 和挂载的 `destination` 均为 guest 路径；bind 挂载的 `source` 为 Android 路径。

### 运行与管理

```sh
"$devtools" --device "$DEVICE_SERIAL" runsc run --bundle ./bundle demo
```

命令等待主进程结束，转发输出，并以程序的退出码退出。示例结束后容器会自动删除。

若要使用 `exec`、`pause` 等管理命令，先让主进程持续运行，再在另一个终端设置同样的 `DEVICE_SERIAL` 与 `devtools`：

```sh
"$devtools" --device "$DEVICE_SERIAL" runsc list
"$devtools" --device "$DEVICE_SERIAL" runsc state demo
"$devtools" --device "$DEVICE_SERIAL" runsc exec demo -- /bin/ls /
"$devtools" --device "$DEVICE_SERIAL" runsc pause demo
"$devtools" --device "$DEVICE_SERIAL" runsc resume demo
"$devtools" --device "$DEVICE_SERIAL" runsc checkpoint --leave-running --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo
"$devtools" --device "$DEVICE_SERIAL" runsc kill demo TERM
```

| 命令 | 作用 |
|---|---|
| `run [--bundle <目录>] <ID>` | 从指定目录或当前目录读取配置并运行，正常结束后删除本次容器 |
| `exec <ID> -- <命令>…` | 在仍运行的容器里启动另一进程 |
| `kill [--all] <ID> [信号]` | 发送信号，缺省为 TERM；使用 Linux 信号名称或编号 |
| `state` / `pause` / `resume` | 查询状态、暂停、恢复 |
| `wait <ID>` | 等待 init 退出并输出含 `id` 和 `exitStatus` 的 JSON；等待者取消不影响容器 |
| `ps [--format table\|json] <ID>` | 显示运行或暂停容器中的 guest 进程；默认表格，json 输出 PID 数组 |
| `checkpoint --image-path <Android 目录> [--leave-running] <ID>` | 把运行中的容器保存成镜像；缺省时容器随后退出 |
| `restore [--bundle <目录>] --image-path <Android 目录> <ID>` | 从镜像恢复并像 `run` 一样等待结束，见 [checkpoint 与 restore](../subsystems/kernel/checkpoint.md) |
| `delete <ID>` / `list` | 删除管理记录或枚举容器 |

本项目的 CLI 提供上述子集；未实现的上游选项会明确报错，见 [DevTools CLI 概览](../subsystems/devtools/overview.md#runsc-命令参考)。

## 4. 运行 x86 / x86_64 程序

把 32 位 `i386` 或 64 位 `x86_64` ELF 放进 rootfs，或经 Docker 拉取 `linux/386`、`linux/amd64` 镜像后，以相同命令运行。Sentry 根据 ELF 格式经 `xta64-x86` / `xta64-x64` 规则选择 APK 中的 `xta64` 加载器；Box64/Box32 兼容层负责装载和库接口，`shim` 翻译全部 x86/x64 指令。

| 输入 | 怎么提供 |
|---|---|
| 被 Box64/Box32 包装的系统库 | 使用 APK 提供的 A64 运行库 |
| 应用自带、未被包装的 x86/x64 库 | 放进 rootfs；必要时在 `process.env` 设置 guest 路径形式的 `BOX64_LD_LIBRARY_PATH` |
| 浮点选项 | 在 `process.env` 中设置；含义与限制见 [x86 / x64 浮点](../subsystems/execution/x64-frontend.md#浮点运算与处理器状态) |

此外，`core.erofs` 在 `/mnt/asl/opt/xta64/wine/` 下内置了原生 ARM64 Wine 10/11 的 ARM64EC/WoW64 仿真 DLL（`asl.xtajit64.dll`、`asl.xtajit.dll`）。配置方法见[原生 ARM64 Wine 仿真器](../subsystems/execution/wine-compat.md)。

不要把“支持 x86/x64 入口”理解为所有软件都兼容。请先查阅 [x86 / x64 前端](../subsystems/execution/x64-frontend.md)与 [x86 / x86_64 兼容层](../subsystems/execution/x64-compat.md)，失败时按[排查流程](troubleshooting.md)收集信息。
