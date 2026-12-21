# 排查运行问题

[文档目录](../README.md) · [运行容器](running.md) · [能力与限制](../architecture/overview.md#已知限制)

先定位失败发生在哪一步，再检查对应日志。保留命令、退出码和 stderr；没有退出结果不能当作程序成功。

```mermaid
flowchart TD
    Start["命令或界面未得到预期结果"] --> Connect{"adb 能看到设备 / App 能打开？"}
    Connect -->|否| Device["检查序列号、USB 调试与授权"]
    Connect -->|是| Service{"Boss / Engine 已就绪？"}
    Service -->|否| UI["打开已安装 App，查看启动错误卡或 logcat"]
    Service -->|是| Domain{"问题属于哪一域？"}
    Domain -->|"运行/文件/网络"| Input["检查 rootfs、权限、网络模式与兼容范围"]
    Domain -->|"显示/媒体"| Media["核对 dev.asl.* 标签、权限/FGS 租约与驱动探测"]
    Domain -->|"蓝牙/vTPM"| Dev["核对系统权限、设备硬件开关与快照限制"]
```

## 连接与启动

| 现象 | 检查与处理 |
|---|---|
| 多台设备时连错目标 | 用 `adb devices -l` 查看设备，在命令前传 `--device <序列号>`，例如 `devtools --device <序列号> runsc list`；它优先于 `ANDROID_SERIAL` |
| CLI 提示未知选项或多余参数 | 用 `devtools --help`、`devtools runsc --help` 或 `devtools runsc help <命令>` 核对支持范围；`--device` 放在 `devtools` 之后、二级命令之前，`--bundle`、`--all` 等子命令选项放在容器 ID 前 |
| CLI 等待前台服务或提示启动被拒绝 | 正常打开一次 App 主界面，再按 CLI 错误定位。部分 ROM 对后台启动有额外限制 |
| 报 `FeatureNotInstalledException`（提示缺少功能模块） | 当前设备通过 Split APK 按需安装时未包含请求的扩展模块（`display`/`audio`/`codec`/`camera`/`bluetooth`/`tpm` 之一）；改用全量单包安装，或用 `tools/device install --splits --features=...` 补装对应 Split APK |
| 安装 APK 后容器消失 | 包管理器会重启应用。部署前先结束容器；不要在测试或运行期间安装 |
| 命令中途断线 | 首次业务 Start 发送后不会自动重放。先用 `list`/`state` 核对状态，再决定下一次操作，见[故障与提交边界](../subsystems/devtools/protocol.md#期限背压与故障处理) |

## Docker Engine 与 Arcane 管理界面

| 现象 | 检查与处理 |
|---|---|
| 启动页超时（45 秒）或弹出错误卡 | 展开错误卡复制原始异常：常见原因包括 `engine` Employee 启动失败、内置 `rosetta/ui` 镜像导入中断或 `rosetta-ui` 容器未在 `127.0.0.1:3552` 监听。先点「重试」，持续失败时抓取 `adb logcat` 并检查 `/data` 剩余空间 |
| 镜像拉取失败或超时 | 在仪表盘底部引擎状态栏点「Rosetta」检查 `daemon.json` 镜像源并运行连通性探测；注意 Android 对本 App 的联网权限、VPN 与防火墙规则同样作用于容器引擎 |
| `docker --context asl` 连不上 | 确认宿主机 `devtools docker` 进程仍在运行且对应设备未断开 USB；`adb forward` 隧道异常时重启 `devtools docker` |
| 切回 App 后 WebView 短暂模糊或重新加载 | Android 在后台回收了 WebView 渲染进程，App 会自动铺模糊截图并恢复状态；恢复失败时点击错误卡重试即可，不影响后台运行中的容器 |

## 图形显示与渲染

| 现象 | 检查与处理 |
|---|---|
| 容器列表没有「打开显示器」入口 | 创建容器时须带有 `--label dev.asl.display=true`；未带该标签的容器不会派生 `display:<containerId>` Employee，也不会暴露 `/dev/dri/{card0,renderD128}`、`/dev/input/event0..3` 及挂载 `/mnt/asl/run/{display,xdg}` |
| 进入显示页黑屏或窗口未出现 | 宿主不提供 Wayland 合成器、也不注入 `WAYLAND_DISPLAY`；先确认容器内已启动 DRM/KMS 合成器/桌面会话（如 `asl-desktop-session` + `phoc`/`kwin_wayland`/`gnome-shell`）或直连 `/dev/dri/card0` 的 KMS 程序。若怀疑特定设备 HWC Overlay 异常，可设置 `adb shell setprop debug.asl.presenter egl` 强制回落 Tier 2 单 Pass GLES 合成对照（恢复默认用空值清空） |
| 3D 渲染未走 Zink 或自定义 Vulkan 驱动未生效 | 默认走 MobileGlues（GL 4.0 over GLES 3.2）+ GLES 3.2 直通。在容器内设置 `ASL_GL_BACKEND=zink` 时要求宿主硬件 Vulkan ≥ 1.1 且满足 Zink 必需特性，不满足条件或仅有软件 Vulkan（SwiftShader/Lavapipe）时**直接报错拒绝启动**（不会静默回落）。使用 `dev.asl.display.vulkan-driver` 指定自定义驱动时，路径无效或未被实际加载同样报错拒绝静默回退，见[客体渲染栈](../subsystems/display/rendering.md) |

## 硬件视频编解码与摄像头

| 现象 | 检查与处理 |
|---|---|
| 没有 `/dev/video32` / `/dev/video33` 或 VA-API 不可用 | 确认容器带有 `--label dev.asl.codec=true`（或 `dev.asl.display=true` 且未设置 `dev.asl.codec=false`）。`CodecTrade` 仅在宿主存在真实硬件编解码器时暴露节点（拒绝软件 `c2.android.*` / `OMX.google.*`），无硬件编解码器时静默不暴露且容器正常启动；独立无头 `dev.asl.codec=true` 无 DRM 节点，不注入 `LIBVA_*` 环境变量（需用 V4L2 M2M，如 `h264_v4l2m2m`），见[硬件视频编解码](../subsystems/media/codec.md) |
| 找不到 `/dev/video0..N` 或开流返回 `-EACCES` | 创建容器须带有 `--label dev.asl.camera=true`。列举设备（`v4l2-ctl --list-devices`）零开镜不需要权限；但实际 `STREAMON` 需要已授予 Android `CAMERA` 权限，且在 Android 11+ 后台启动 `camera` FGS 受系统限制时也会返回 `-EACCES`，请先打开 App 主界面或授予相机权限，见[摄像头子系统](../subsystems/media/camera.md) |
| `HW_AHB` 摄像头流活跃期调用 `mmap()` 返回 `EINVAL` | `VIDIOC_EXPBUF` + `NV12` 且 `STREAMON` 前未调用 `mmap()` 的队列走 `HW_AHB` 零拷贝通路，活跃期禁止 `mmap()`；需要 CPU 读像素请走 `MMAP` 或非 `NV12` 格式 |

## 音频与麦克风

| 现象 | 检查与处理 |
|---|---|
| 容器内播放无声 | 确认容器创建时带有 `--label dev.asl.audio=true`，且容器内环境变量 `PULSE_SERVER` 为 `unix:/mnt/asl/run/pulse/native`；可在宿主检查 `adb logcat` 是否有 `AudioTrade` 启动错误 |
| 播放被系统静音或切后台后中断 | `AudioTrade` 全局持有一份 Android 音频焦点：来电、导航播报或其他媒体应用抢占焦点时，焦点状态机会按 Android 音频焦点回调暂停/降低输出并在焦点归还后恢复；若系统拒绝焦点（logcat 出现 `Android denied audio focus`），关闭占用焦点的其他应用后重试，见[音频子系统](../subsystems/media/audio.md) |
| 录音（`parec`/`arecord`）立刻返回 `Access denied` 或流被断开 | 确认已授予 App `RECORD_AUDIO` 权限（`asl_input` 实时检查权限，不缓存旧态；`asl_output.monitor` 环回不受影响）。在 Android 11+ 冷后台尝试启动录音若被系统拒绝 `microphone` FGS 租约，也会立即断开客体采集流，需先让 App 进入前台 |

## 蓝牙与虚拟 TPM

| 现象 | 检查与处理 |
|---|---|
| `socket(AF_BLUETOOTH)` 返回 `EAFNOSUPPORT` 或 `SetPowered` 报 `RFKILLED` / `PERMISSION_DENIED` | 确认容器带有 `--label dev.asl.bluetooth=true`（子容器不支持）；确认 Android 系统蓝牙已打开并已授予本 App 蓝牙权限（应用层无法静默开启系统蓝牙）。原始 HCI（`HCI_CHANNEL_RAW`/`USER`）与音频 Profile（A2DP/HFP）返回 `EOPNOTSUPP`，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| 开启硬件扩展或 `host` 网络的容器无法 `checkpoint` | `dev.asl.display`、`dev.asl.codec`、`dev.asl.camera`、`dev.asl.bluetooth` 以及 `--network host` 模式均显式拒绝 checkpoint/restore；仅 `dev.asl.tpm=true` 支持热 checkpoint/restore（且快照密文绑定当前设备 AndroidKeyStore 密钥，不可跨设备恢复），见 [Checkpoint 与 Restore](../subsystems/kernel/checkpoint.md#契约与限制) |

## 文件和程序

| 现象 | 检查与处理 |
|---|---|
| 提示找不到程序或解释器 | `config.json` 在宿主机上，`root.path` 指向 Android 上的目录。核对命令在 guest 根目录中是否存在、是否有执行权限，以及 ELF 需要的加载器和库 |
| x64 程序缺少共享库 | 被 Box64 包装的系统库由运行资源提供；未被包装的应用库由 rootfs 提供。`BOX64_LD_LIBRARY_PATH` 使用 guest 路径 |
| 文件显示 root 属主，但仍被拒绝 | guest 的 UID 0 不是 Android root。宿主身份、只读挂载和系统策略仍然生效，见 [decorfs 所有权与权限](../subsystems/decorfs/overview.md#所有权权限扩展属性与-inode-生命周期) |
| App 的 cache 目录内容消失 | 缓存目录可能被 Android 回收。持久输入放在 `files/` 等调用方管理的目录，并检查 `/data` 空间；不存在适用于所有设备的固定剩余空间阈值 |
| 终端 ioctl 或窗口控制失败 | 当前保留真实宿主错误，不提供 TTY 降级，见[终端边界](../subsystems/kernel/capabilities.md#真实-pty-fd) |
| App 不在前台时容器明显变慢 | 系统按进程状态把进程放进调度组（cpuset 与 cpu cgroup），见 [Employee 的调度组](../subsystems/process/architecture.md#调度组)。App 在前台时整棵 Employee 树位于 `top-app`；退后台后降到 `foreground` 或 `background`（部分设备仅分配小核）。可用 `adb shell cat /proc/<PID>/cpuset` 查看当前分组，性能测量须注明前后台条件 |
| 未支持指令、信号或系统调用差异 | 先核对[当前限制](../architecture/overview.md#已知限制)与 [x86_64 兼容层](../subsystems/execution/x64-compat.md)，不要根据一次失败直接判断是哪一层的问题 |

## 提交问题时带上什么

| 信息 | 为什么需要 |
|---|---|
| 源码提交、APK 类型与 SHA-256 | 确认实际运行的产物；debug/release 性能不同 |
| 设备型号、Android API、页大小 | 定位平台能力与宿主限制 |
| 原命令、OCI 配置、程序与库的版本 | 重现输入；报告前删去其中的私密数据 |
| 完整退出码、stdout/stderr、最小复现步骤 | 区分启动失败、程序失败、超时和缺失输出 |

维护者的进一步验证入口见[测试](../testing/overview.md)。已有结论和未覆盖范围见[验收结果](../results/acceptance.md)。
