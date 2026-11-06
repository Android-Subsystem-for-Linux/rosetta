# 运行容器

[文档目录](../README.md) · [总体架构](../architecture/overview.md) · [构建](../development/building.md)

本页说明怎样把 Rosetta 装到 Android 设备上，并从 Mac 运行一个 arm64 或 x86_64 的 Linux 程序。

```mermaid
flowchart LR
    Build["1 构建并安装 APK"] --> Rootfs["2 在设备上准备 rootfs"]
    Rootfs --> Bundle["3 在 Mac 上写 OCI bundle"]
    Bundle --> Run["4 runsc run / exec / kill"]
```

## 需要什么

| 项目 | 要求 |
|---|---|
| 设备 | arm64 Android 8.0（API 26）及以上，4 KiB 内存页。真机或 ARM64 模拟器都能运行；性能只看真机 |
| 开发机 | macOS 与 adb；完整工具链见[构建](../development/building.md#环境) |
| 程序 | 调用方事先准备的 Linux rootfs 目录（例如发行版的 arm64 minirootfs），放在设备上 App 能访问的位置 |

## 1. 构建与安装

```sh
git clone --recursive <仓库地址> && cd rosetta
./gradlew :app:assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
adb shell cmd package compile -m speed -f com.github.rosetta.app
(cd core && go build -o ../tests/build/runsc ./cmd/runsc)
```

- `cmd package compile` 预先处理 dex；不做的话每个 Worker 进程出生时都要现场处理，原因见[构建](../development/building.md#常用命令)。
- 安装或覆盖安装会让系统重启应用，**正在运行的容器全部终止**。
- 首次安装后先打开一次 App 主界面。部分 ROM 在应用打开过之前拒绝从 shell 启动它的前台服务。
- `runsc` 是 Mac 本机程序，经 adb 连接设备，不推送到设备上。

## 2. 在设备上准备 rootfs

rootfs 是普通目录，框架不安装、补齐或改写其中的程序（见 [rootfs 输入](../runtime/rootfs.md)）。debug 包可以用 `run-as` 以 App 的身份布置到它的私有目录：

```sh
adb push rootfs.tar /data/local/tmp/rootfs.tar
adb shell "run-as com.github.rosetta.app sh -c 'mkdir -p files/rootfs && tar -xf /data/local/tmp/rootfs.tar -C files/rootfs'"
```

整条命令要作为一个字符串交给 `adb shell`，否则 `&&` 之后的部分会在设备 shell 里以 shell 身份执行。release 包不能 `run-as`，由调用方 App 自己写入 rootfs。

文件的属主、权限位与扩展属性由 appfs 按 guest 语义保存，宿主文件仍归 App 的 UID 所有，见[所有权与权限](../storage/metadata/overview.md)。

## 3. 写 OCI bundle

bundle 是 Mac 上的一个目录，里面只需要 `config.json`。`root.path` 写设备上的路径：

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

bind 挂载的源路径同样是设备路径。CLI 不把它们解释成 Mac 路径。

## 4. 运行与管理

```sh
export ANDROID_SERIAL=<设备序列号>   # 只连了一台设备时可省略
tests/build/runsc run --bundle ./bundle demo
tests/build/runsc exec demo -- /bin/ls /
tests/build/runsc list
tests/build/runsc kill demo KILL
tests/build/runsc delete demo
```

| 命令 | 作用 |
|---|---|
| `run --bundle <目录> <ID>` | 创建并启动容器，转发本机 stdin/stdout/stderr，以 guest 主进程的退出码退出；正常结束后自动删除容器 |
| `exec <ID> [--] <命令>…` | 在运行中的容器里启动新进程 |
| `kill [--all] <ID> [信号]` | 发送信号，缺省 SIGTERM；信号名与编号按 Linux 解释 |
| `state` / `pause` / `resume` / `delete <ID>` | 查询、暂停、恢复、删除 |
| `list` | 列出容器 |

上游 runsc 的其他全局旗标（如 `-network`）被接受并忽略，只有 `--bundle` 生效。接入流程见 [Mac runsc 接入](../ipc/runsc-grpc.md)。

## x86_64 程序

把 x86_64 ELF 放进 rootfs 后直接运行，不需要额外配置。Sentry 按 ELF 魔数把它交给 APK 自带的 `/sys/kernel/xta64/loader`：Box64 的兼容层负责装载、动态链接与 libc 等系统库的包装（使用 APK 自带的 arm64 glibc），x64 指令由 shim 翻译执行，见 [Box64](../x64/box64.md)。

| 项目 | 说明 |
|---|---|
| 依赖库 | Box64 包装的系统库不需要 x86_64 版本；程序自带或 Box64 不包装的库（例如 libstdc++）放在 rootfs 中，用 `BOX64_LD_LIBRARY_PATH` 指向它们 |
| Box64 选项 | 在 OCI `process.env` 里照常设置 `BOX64_*`。Sentry 预设 `BOX64_RCFILE`（APK 自带的 box64rc）与 Box64 缓存目录 |
| 浮点选项 | `BOX64_DYNAREC_FASTNAN`、`BOX64_DYNAREC_FASTROUND` 同时决定 shim 的 SSE 浮点路径，默认与 Box64 相同，见 [x64 前端](../shim/x64.md#x64-sse-浮点)。Box64 dynarec 的其他选项不影响 shim |

## 常见问题

| 现象 | 原因与处理 |
|---|---|
| 安装新 APK 后容器全部退出 | 包管理器重启了应用；安装前先结束容器 |
| `runsc` 一直等待前台服务 | 打开一次 App 主界面后重试 |
| 放在 App `cache/` 下的文件消失 | 设备 `/data` 剩余空间低于约 500 MB 时系统回收应用缓存目录；rootfs 放在 `files/` 下，用 `adb shell df -h /data` 检查空间 |
| 程序报告 ioctl、TTY 或页大小相关错误 | 属于[已知限制](../architecture/overview.md#已知限制)，宿主错误原样返回 |
