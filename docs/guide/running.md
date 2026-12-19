# 运行容器

[文档目录](../README.md) · [术语](glossary.md) · [排查问题](troubleshooting.md)

本页带你从源码构建调试 APK，通过手机 App、主机 Docker CLI 或底层 `devtools runsc` 在 Android 上运行 Linux 容器（含图形桌面与音频）。除 `adb shell` 后的设备命令外，示例均在**宿主机（macOS / Linux / Windows）仓库根目录**执行。

```mermaid
flowchart TB
    Build["1. 环境与安装<br/>检查设备 · 安装 Rosetta APK"] --> Choice{"2. 选择运行方式"}
    Choice -->|"推荐"| Docker["手机 App 或主机 devtools docker<br/>拉取镜像 · 启用显示与音频"]
    Choice -->|"进阶 OCI"| Runsc["3. 直接使用 devtools runsc<br/>准备 rootfs + config.json"]
```

## 1. 环境与安装

### 需要什么

| 项目 | 要求 |
|---|---|
| 设备 | arm64 Android 10.0（API 29）以上，宿主页大小为 4 KiB。支持的环境与已测试范围是两回事，见[验收结果](../results/acceptance.md) |
| 宿主机 | macOS、Linux 或 Windows（x86_64 / arm64），已安装 `adb`，构建源码另需[构建工具链](../development/building.md#环境) |
| 程序输入 | Docker 镜像（经手机 App 或 `devtools docker`）或自行准备的 Linux rootfs 目录（经 `devtools runsc`） |

先选择设备并检查页大小：

```sh
adb devices -l
DEVICE_SERIAL=<设备序列号>
adb -s "$DEVICE_SERIAL" shell getconf PAGE_SIZE
```

最后一条需要返回 `4096`，当前不支持 16 KiB 页设备。页大小不是 APK 的 ELF 文件对齐要求，两者不要混淆。

`DEVICE_SERIAL` 是本页示例的 shell 变量；每次 `devtools` 调用都显式传入 `--device`，不需要修改环境变量。设备选择规则见 [DevTools CLI 概览](../subsystems/devtools/overview.md#runsc-命令参考)。

### 构建与安装

首次获取源码时带上子模块；已有源码可跳过前两条：

```sh
git clone --recursive <仓库地址>
cd rosetta
bazel run --config=local //tools/device -- install --serial "$DEVICE_SERIAL"
adb -s "$DEVICE_SERIAL" shell cmd package compile -m speed -f com.github.asl.rosetta
adb -s "$DEVICE_SERIAL" shell am start -n com.github.asl.rosetta/.MainActivity
bazel build //devtools/cli:devtools
devtools=bazel-bin/devtools/cli/devtools
```

安装会重启应用并终止现有容器，先确认没有运行中的工作。首次安装后打开 App，使设备满足正常启动前台服务的条件。

App 的「后台运行」通知说明 Linux 容器与内置管理界面所需的运行支持。点击通知返回已有管理页面；界面已销毁时重新打开。通知默认静音、不振动、不显示桌面角标，展开可查看用途说明。后台服务存在不代表某个容器已经启动成功。

管理界面首次打开并在前台稳定停留 3 秒后，会通过统一权限弹窗汇总介绍当前设备适用且尚未授予的运行期权限（如 Android 13+ 运行状态通知与蓝牙权限，支持按需勾选）。点击「允许」拉起系统授权框；「暂时不用」或关闭说明后不再重复主动提示（后续新增扩展权限仅增量提示新项）。拒绝通知或蓝牙权限不阻止前台服务与普通容器运行，之后可随时从系统的应用权限设置开启。

`devtools` 是 **宿主程序**，通过 adb 连接设备，不需要推送到 Android：`devtools docker` 让本机的 `docker` CLI 使用设备的 Docker Engine，`devtools runsc` 操作设备上的底层 OCI 容器。`cmd package compile` 请求系统预先处理应用代码，具体效果取决于 ROM 和 APK 类型，见[构建说明](../development/building.md#发布构建与-16-kb-对齐)。版本升级不提供数据迁移；需要从空数据部署时，按[设备规则](../testing/overview.md#设备规则)操作。

### 直接下载宿主 CLI

不构建仓库也能取得与设备上 APK 同版本的 `devtools`。APK 的 `assets/host/devtools` 是单一跨平台（macOS / Linux / Windows，x86_64 + aarch64）Fat APE 可执行文件，不再区分系统与架构路径：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/host/devtools > devtools.new
chmod +x devtools.new && ./devtools.new runsc --version
```

`content read` 的退出码不能证明传输完整，非空也不排除中断。先写临时文件，核对长度或 SHA-256 后再替换本机的 `devtools`。Windows 保存为 `devtools.exe`，用 `cmd.exe /d /c "adb ... > devtools.exe"` 重定向：保留 `shell -T`，不把 stderr 合进文件。资产的组织方式见[宿主工具资产](../subsystems/kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)。

Provider 的路由（`/host/devtools`、`/attach/<port>/<token>` 与 `/help`）用法可以直接向设备上的 APK 查询：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/help
```

## 2. 在手机 App 与主机 Docker CLI 中运行

### 在手机 App 中使用

打开 Rosetta 后，App 自动连接内置 `engine` Employee，按需从 APK 导入 `rosetta/ui` 镜像并启动 `rosetta-ui` 容器、自动登录管理界面：

- 在「镜像」中拉取镜像，在「容器」中创建并管理容器（查看状态、日志与交互终端）；
- 给容器启用 `dev.asl.display=true` 后，可在容器列表中点击「打开显示器」进入全屏虚拟显示页，退出后返回同一仪表盘；
- 给容器启用 `dev.asl.audio=true` 后，容器内 `PULSE_SERVER` 自动就绪，播放音频直通宿主 Oboe 混音输出；
- 给容器启用 `dev.asl.bluetooth=true` 并授予蓝牙权限后，容器内暴露 `/sys/class/bluetooth/hci0` 与 `AF_BLUETOOTH`（支持 BLE 扫描/GATT、RFCOMM 与 L2CAP CoC），见[虚拟蓝牙](../subsystems/kernel/bluetooth.md)；
- 点击底部引擎状态栏的「Rosetta」可查看本机引擎信息、配置 `daemon.json` 镜像源并诊断连通性。

### 使用 Docker CLI（含显示与音频）

大多数场景可在宿主机上直接通过标准 Docker CLI 与 Compose 操作手机上的引擎：

```sh
# 1. 启动 Docker API 隧道（保持前台或在后台运行，自动创建 asl context）
"$devtools" --device "$DEVICE_SERIAL" docker &

# 2. 运行标准 Linux 容器（支持 linux/arm64 与 linux/amd64）
docker --context asl run --rm alpine uname -m

# 3. 启用图形显示（DRM/KMS / GPU / 硬解视频）与音频（PulseAudio / Oboe）
docker --context asl run -d --name desktop \
  --label dev.asl.display=true \
  --label dev.asl.audio=true \
  ubuntu:24.04 sleep infinity

# 4. 使用仓库内置 Phosh 移动桌面 Dockerfile 直接构建并运行开箱即用的图形桌面
docker --context asl build -t rosetta-phosh:trixie tests/desktop/phosh
docker --context asl run -d --name rosetta-desktop rosetta-phosh:trixie
```

`tests/desktop/phosh/Dockerfile` 已内置 `dev.asl.display=true` / `dev.asl.audio=true` 标签与默认启动脚本，启动后在手机 App 容器列表点击「打开显示器」即可进入全屏 Phosh 桌面；也可以在宿主机通过 `"$devtools" --device "$DEVICE_SERIAL" display open <容器 ID>` / `display close` 远程拉起或关闭 App 的全屏显示页。更多桌面环境（Plasma Mobile / KWin 6、GNOME Shell）与底层机制见[原生桌面与输入法接入](../subsystems/media/wayland.md)、[容器引擎](../subsystems/engine/overview.md#docker-api)、[图形与媒体架构](../subsystems/media/architecture.md)与[音频子系统](../subsystems/media/audio.md)。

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

框架不会自动安装或修补 rootfs 中的软件。文件属性如何呈现为 Linux 的 UID/GID，见[decorfs 所有权与权限](../subsystems/storage/overview.md#所有权权限扩展属性与-inode-生命周期)。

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

示例路径假定 App 位于 Android 主用户（user 0）。其他 Android 用户应填写实际 App 数据目录。`process.args`、`cwd` 和挂载的 `destination` 都是 guest 路径；bind 挂载的 `source` 是 Android 路径。

### 运行与管理

```sh
"$devtools" --device "$DEVICE_SERIAL" runsc run --bundle ./bundle demo
```

命令等待主进程结束，转发输出，并以程序的退出码退出。这个示例结束后容器会自动删除。

若要使用 `exec`、`pause` 等管理命令，先让主进程持续运行。例如把 `process.args` 改为 rootfs 中可用的长任务，再在另一个终端设置同样的 `DEVICE_SERIAL` 与 `devtools`：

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
| `wait <ID>` | 等待 init 退出并输出包含 `id` 和 `exitStatus` 的 JSON；等待者取消不影响容器，CLI 成功返回 0 |
| `ps [--format table\|json] <ID>` | 显示运行或暂停容器中的 guest 进程；默认表格，json 输出 PID 数组 |
| `checkpoint --image-path <Android 目录> [--leave-running] <ID>` | 把运行中的容器保存成镜像；缺省时容器随后退出 |
| `restore [--bundle <目录>] --image-path <Android 目录> <ID>` | 从镜像恢复并像 `run` 一样等待结束，见 [checkpoint 与 restore](../subsystems/kernel/checkpoint.md) |
| `delete <ID>` / `list` | 删除管理记录或枚举容器 |

本项目的 CLI 提供上述子集；未实现的上游选项会明确报错，见 [DevTools CLI 概览](../subsystems/devtools/overview.md#runsc-命令参考)。

## 4. 运行 x86_64 程序

把 x86_64 ELF 放进 rootfs（或经 Docker 拉取 `linux/amd64` 镜像）后，以相同命令运行。Sentry 根据 ELF 格式选择 APK 中的 xta64 加载器；Box64 兼容层负责装载和库接口，shim 翻译 x64 指令。

| 输入 | 怎么提供 |
|---|---|
| 被 Box64 包装的系统库 | 使用 APK 提供的 A64 运行库 |
| 应用自带、未被包装的 x64 库 | 放进 rootfs；必要时在 `process.env` 设置 guest 路径形式的 `BOX64_LD_LIBRARY_PATH` |
| 浮点选项 | 在 `process.env` 中设置；含义与限制见 [x64 浮点](../subsystems/execution/x64-frontend.md#浮点运算与处理器状态) |

不要把“支持 x64 入口”理解为所有 x64 软件都兼容。先看 [x64 前端](../subsystems/execution/x64-frontend.md)与 [x86_64 兼容层](../subsystems/execution/x64-compat.md)，失败时按[排查流程](troubleshooting.md)收集信息。
