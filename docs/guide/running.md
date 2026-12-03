# 运行容器

[文档目录](../README.md) · [术语](glossary.md) · [排查问题](troubleshooting.md)

本页带你从源码构建调试 APK，在 Android 上准备一个 Linux 根目录，再从 Mac 运行程序。所有 shell 示例都在 **Mac 终端、仓库根目录** 执行；只有 `adb shell` 后面的命令在设备上执行。

```mermaid
flowchart LR
    Build["构建并安装 App"] --> Files["把 Linux 文件放到设备"]
    Files --> Config["在 Mac 编写 config.json"]
    Config --> Run["runsc 启动程序"]
    Run --> Output["接收输出和退出码"]
```

## 需要什么

| 项目 | 要求 |
|---|---|
| 设备 | arm64 Android 8.0（API 26）以上，宿主页大小为 4 KiB。支持的环境与已测试范围是两回事，见[验收结果](../results/acceptance.md) |
| 开发机 | macOS、adb，以及[构建工具链](../development/building.md#环境) |
| 程序输入 | 你准备的 Linux rootfs，即包含程序及其依赖的根目录；例如有 `/bin/sh` 的 arm64 根目录 |

先选择设备并检查页大小：

```sh
adb devices -l
DEVICE_SERIAL=<设备序列号>
adb -s "$DEVICE_SERIAL" shell getconf PAGE_SIZE
```

最后一条需要返回 `4096`，当前不支持 16 KiB 页设备。页大小不是 APK 的 ELF 文件对齐要求，两者不要混淆。

`DEVICE_SERIAL` 是本页示例的 shell 变量；每次 `devtools` 调用都显式传入 `--device`，不需要修改环境变量。设备选择规则见 [CLI 参数](../ipc/runsc-grpc.md#命令与路径)。

## 1. 构建与安装

首次获取源码时带上子模块；已有源码可跳过前两条：

```sh
git clone --recursive <仓库地址>
cd rosetta
android/gradlew -p android :app:assembleDebug
adb -s "$DEVICE_SERIAL" install -r android/app/build/outputs/apk/debug/app-debug.apk
adb -s "$DEVICE_SERIAL" shell cmd package compile -m speed -f com.github.rosetta.app
adb -s "$DEVICE_SERIAL" shell am start -n com.github.rosetta.app/.MainActivity
bazel build //host/devtools:devtools
devtools=bazel-bin/host/devtools/devtools
```

安装会重启应用并终止现有容器，先确认没有运行中的工作。首次安装后打开 App，使设备满足正常启动前台服务的条件。

App 的「后台运行」通知说明 Linux 容器与内置管理界面所需的运行支持。点击通知返回已有管理页面；界面已销毁时重新打开。通知默认静音、不振动、不显示桌面角标，展开可查看用途说明。后台服务存在不代表某个容器已经启动成功。

Android 13 及以上在管理界面首次打开并在前台稳定停留 3 秒后介绍通知权限。点击「开启通知」再显示系统授权框；「暂时不用」或关闭说明后不再主动提示。拒绝通知权限不阻止启动前台服务，之后可从系统的应用通知设置开启。

`devtools` 是 **宿主程序**，通过 adb 连接设备，不需要推送到 Android：`devtools runsc` 操作设备上的容器，`devtools docker` 让本机的 `docker` CLI 使用设备的 Docker Engine，见[容器引擎](../engine/overview.md#docker-api)。`cmd package compile` 请求系统预先处理应用代码，具体效果取决于 ROM 和 APK 类型，见[构建说明](../development/building.md#发布构建)。版本升级不提供数据迁移；需要从空数据部署时，按[设备规则](../testing/overview.md#设备规则)操作。

### 直接下载宿主 CLI

不构建仓库也能取得与设备上 APK 同版本的 `devtools`。APK 的 `assets/host/devtools` 是单一跨平台（macOS / Linux / Windows，x86_64 + aarch64）Fat APE 可执行文件，不再区分系统与架构路径：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.rosetta.app.devtools/host/devtools > devtools.new
chmod +x devtools.new && ./devtools.new runsc --version
```

`content read` 的退出码不能证明传输完整，非空也不排除中断。先写临时文件，核对长度或 SHA-256 后再替换本机的 `devtools`。Windows 保存为 `devtools.exe`，用 `cmd.exe /d /c "adb ... > devtools.exe"` 重定向：保留 `shell -T`，不把 stderr 合进文件。资产的组织方式见[宿主工具资产](../runtime/assets.md#宿主工具资产)。

Provider 的两条路径做什么、怎么读，可以直接问设备上的 APK：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.rosetta.app.devtools/help
```

## 2. 在设备上准备 rootfs

rootfs 是普通目录，不是 APK 运行资源，也不是 OCI 配置。以下示例假定 Mac 上的 `rootfs.tar` 解包后直接得到 `bin/`、`lib/` 等内容，而不是多包一层目录。

```sh
adb -s "$DEVICE_SERIAL" push rootfs.tar /data/local/tmp/rosetta-rootfs.tar
adb -s "$DEVICE_SERIAL" shell "run-as com.github.rosetta.app sh -c 'mkdir -p files/rootfs && tar -xf /data/local/tmp/rosetta-rootfs.tar -C files/rootfs'"
adb -s "$DEVICE_SERIAL" shell rm /data/local/tmp/rosetta-rootfs.tar
```

`run-as` 使文件由调试 App 的身份写入。完整的设备端命令要放在同一个引号内，避免 `&&` 后面的部分换成其他身份执行。release 包不能使用 `run-as`，其文件由调用方 App 准备。

框架不会自动安装或修补 rootfs 中的软件。文件属性如何呈现为 Linux 的 UID/GID，见[文件权限](../storage/decorfs/ownership.md)。

## 3. 写 OCI bundle

**bundle** 是 Mac 上的配置目录；**rootfs** 是设备上的程序目录。先创建 `bundle/`，在其中保存以下 `config.json`：

```json
{
  "ociVersion": "1.0.2",
  "process": {
    "args": ["/bin/sh", "-c", "uname -m; echo hello"],
    "env": ["PATH=/usr/sbin:/usr/bin:/sbin:/bin"],
    "cwd": "/"
  },
  "root": {"path": "/data/user/0/com.github.rosetta.app/files/rootfs"},
  "mounts": [
    {"destination": "/proc", "type": "proc"},
    {"destination": "/tmp", "type": "tmpfs"},
    {"destination": "/dev", "type": "devtmpfs"}
  ]
}
```

```mermaid
flowchart LR
    Bundle["Mac：bundle/config.json"] --> Root["root.path：Android 上的目录"]
    Root --> Guest["guest 看到的 / 根目录"]
    Args["process.args：/bin/sh"] --> Guest
```

示例路径假定 App 位于 Android 主用户（user 0）。其他 Android 用户应填写实际 App 数据目录。`process.args`、`cwd` 和挂载的 `destination` 都是 guest 路径；bind 挂载的 `source` 是 Android 路径。

## 4. 运行与管理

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
"$devtools" --device "$DEVICE_SERIAL" runsc checkpoint --leave-running --image-path /data/user/0/com.github.rosetta.app/files/checkpoints/demo demo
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
| `restore [--bundle <目录>] --image-path <Android 目录> <ID>` | 从镜像恢复并像 `run` 一样等待结束，见 [checkpoint 与 restore](../runtime/checkpoint.md) |
| `delete <ID>` / `list` | 删除管理记录或枚举容器 |

本项目的 CLI 提供上述子集；未实现的上游选项会明确报错，见[CLI 契约](../ipc/runsc-grpc.md#命令与路径)。

## x86_64 程序

把 x86_64 ELF 放进 rootfs 后，以相同命令运行。Sentry 根据 ELF 格式选择 APK 中的 xta64 加载器；Box64 兼容层负责装载和库接口，shim 翻译 x64 指令。

| 输入 | 怎么提供 |
|---|---|
| 被 Box64 包装的系统库 | 使用 APK 提供的 A64 运行库 |
| 应用自带、未被包装的 x64 库 | 放进 rootfs；必要时在 `process.env` 设置 guest 路径形式的 `BOX64_LD_LIBRARY_PATH` |
| 浮点选项 | 在 `process.env` 中设置；含义与限制见[x64 浮点](../shim/x64/floating-point.md) |

不要把“支持 x64 入口”理解为所有 x64 软件都兼容。先看[指令范围](../shim/x64/overview.md)与[兼容边界](../x64/box64.md)，失败时按[排查流程](troubleshooting.md)收集信息。
