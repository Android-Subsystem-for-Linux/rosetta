# 排查运行问题

[文档目录](../README.md) · [运行容器](running.md) · [能力与限制](../architecture/overview.md#已知限制)

先定位失败发生在哪一步，再检查对应日志。保留命令、退出码和 stderr；没有退出结果不能当作程序成功。

```mermaid
flowchart TD
    Start["命令或界面未得到预期结果"] --> Connect{"adb 能看到设备 / App 能打开？"}
    Connect -->|否| Device["检查序列号、USB 调试与授权"]
    Connect -->|是| Service{"Supervisor / Engine 已就绪？"}
    Service -->|否| UI["打开已安装 App，查看启动错误卡或 logcat"]
    Service -->|是| Domain{"问题属于哪一域？"}
    Domain -->|"运行/文件/网络"| Input["检查 rootfs、权限、网络模式与兼容范围"]
    Domain -->|"显示/媒体"| Media["核对 dev.asl.* 标签、权限/FGS 租约与驱动探测"]
    Domain -->|"蓝牙/USB/vTPM"| Dev["核对系统权限、硬件开关与快照限制"]
    Domain -->|"推理/字体/CA"| InfCa["核对 Split 安装、后端探针、模型路径与 CA 快照"]
```

## 连接与启动

| 现象 | 检查与处理 |
|---|---|
| 多台设备时连错目标 | 用 `adb devices -l` 确认序列号，在二级命令前传 `--device <序列号>`；它优先于 `ANDROID_SERIAL` |
| CLI 提示未知选项或多余参数 | 用 `devtools --help` 或 `devtools runsc help <命令>` 核对支持范围；`--device` 放在二级命令前，`--bundle` 等放在容器 ID 前 |
| CLI 等待前台服务或提示启动被拒绝 | 正常打开一次 App 主界面，再按 CLI 错误定位；部分 ROM 对后台启动有额外限制 |
| 报 `FeatureNotInstalledException` | 缺少请求的 Split（`graphics`/`audio`/`codec`/`camera`/`bluetooth`/`usb`/`tpm`/`inference`/`inference_qnn`/`inference_neuropilot`/`devtools`）；用单包或 `--splits --features=...` 补装 |
| 安装 APK 后容器消失 | 包管理器会重启应用；部署前先结束容器，不要在测试或运行期间安装 |
| 命令中途断线 | 首次业务 Start 发送后不会自动重放；先用 `list`/`state` 核对状态再决定下一步，见[故障与提交边界](../subsystems/devtools/protocol.md#期限背压与故障处理) |

## Docker Engine 与 WebUI 管理界面

| 现象 | 检查与处理 |
|---|---|
| 启动页超时（45 秒）或弹出错误卡 | 展开错误卡复制原始异常，排查 `engine` 启动、`:webui` 服务启动或 `127.0.0.1:3552` 监听（端口冲突时自动回落随机端口）；持续失败时抓 `adb logcat` 并查 `/data` 剩余空间 |
| 镜像拉取失败或超时 | 点击引擎状态栏「Rosetta」检查 `daemon.json` 镜像源并探测连通性；Android 对本 App 的联网、VPN 与防火墙规则同样作用于引擎 |
| `docker --context asl` 连不上 | 确认宿主机 `devtools docker` 仍在运行且 USB 未断开；`adb forward` 隧道异常时重启 `devtools docker` |
| 切回 App 后 WebView 短暂模糊或重载 | Android 后台回收了 WebView 渲染进程，App 会自动铺模糊截图并恢复状态；恢复失败时点击重试即可，不影响后台容器 |

## 图形显示与渲染

| 现象 | 检查与处理 |
|---|---|
| 容器列表没有「打开显示器」入口 | 创建容器须带 `--label dev.asl.graphics=true`；未启用时不会派生 `graphics:<containerId>`，也不暴露 DRM/输入节点与 `/mnt/asl/run/graphics` |
| 进入显示页黑屏或窗口未出现 | 宿主不提供 Wayland 合成器；确认容器内已启动 DRM/KMS 合成器或桌面会话（如 `asl-desktop-session` + `phoc`/`kwin_wayland`/`gnome-shell`） |
| 特定设备 HWC Overlay 显示异常 | 执行 `adb shell setprop debug.asl.presenter egl` 强制切换 Tier 2 单 Pass GLES 合成对照，恢复默认用空值清空属性 |
| `ASL_GL_BACKEND=zink` 报错拒绝启动 | Zink 要求宿主硬件 Vulkan ≥ 1.1 且满足必需特性；不满足或仅有软件 Vulkan（SwiftShader/Lavapipe）时直接报错，不静默回落 |
| 自定义 Vulkan 驱动未生效或报错 | `dev.asl.graphics.vulkan-driver` 路径无效或驱动未被实际加载时直接拒绝启动，不静默回退，见[客体渲染栈](../subsystems/graphics/rendering.md) |

## 硬件视频编解码与摄像头

| 现象 | 检查与处理 |
|---|---|
| 容器内没有 `/dev/video32` 或 `/dev/video33` | 确认带有 `dev.asl.codec=true`（或 `dev.asl.graphics=true` 且未禁用 `codec`）；`CodecService` 拒绝软件编解码器，宿主无真实硬件编解码器时静默不暴露 |
| 无头模式 `dev.asl.codec=true` 下 VA-API 不可用 | 无头模式没有 DRM 节点，不注入 `LIBVA_*` 环境变量；请直接使用 V4L2 M2M 接口（如 `h264_v4l2m2m`），见[硬件视频编解码](../subsystems/media/codec.md) |
| 找不到 `/dev/video0..N` 或开流返回 `-EACCES` | 创建容器须带 `dev.asl.camera=true`；列举设备零开镜无需权限，但 `STREAMON` 需已授予 `CAMERA` 权限且在 Android 11+ 满足 `camera` FGS 前台条件 |
| `HW_AHB` 摄像头流活跃期调用 `mmap()` 返回 `EINVAL` | `VIDIOC_EXPBUF` + `NV12` 且 `STREAMON` 前未调用 `mmap()` 走 `HW_AHB` 零拷贝通路，活跃期禁止 `mmap()`；需 CPU 读像素请用 `MMAP` 或非 `NV12` 格式 |

## 音频与麦克风

| 现象 | 检查与处理 |
|---|---|
| 容器内播放无声 | 确认容器带有 `dev.asl.audio=true`，且 `PULSE_SERVER` 为 `unix:/mnt/asl/run/pulse/native`；检查 `adb logcat` 是否有 `AudioService` 错误 |
| 播放被静音或切后台后中断 | `AudioService` 持有全局音频焦点，来电或其他媒体应用抢占时会暂停或降音并在归还后恢复；若 logcat 报 `Android denied audio focus`，关闭占用焦点的应用后重试 |
| 录音立刻报 `Access denied` 或断开 | 确认已授予 `RECORD_AUDIO` 权限（`asl_input` 实时检查权限；`asl_output.monitor` 不受影响）；Android 11+ 冷后台申请 `microphone` FGS 被拒也会断开采集流，需先打开 App 前台 |

## 蓝牙、USB 与虚拟 TPM

| 现象 | 检查与处理 |
|---|---|
| `socket(AF_BLUETOOTH)` 报 `EAFNOSUPPORT` 或 `SetPowered` 失败 | 确认容器带有 `dev.asl.bluetooth=true`（子容器不支持），且系统蓝牙已开并授予蓝牙权限；原始 HCI 与 A2DP/HFP 返回 `EOPNOTSUPP`，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| 容器内看不到 `/dev/bus/usb` 或读写打开报 `EACCES` | 确认带有 `dev.asl.usb=true`（子容器不支持）；首次读写打开时需在 Android 屏幕确认逐设备权限弹窗，部分被内核驱动占用的接口调用 `USBDEVFS_DISCONNECT` 可能因 OEM SELinux 返回 `EACCES`/`EBUSY`，见[USB 直通](../subsystems/devices/usb.md) |
| 容器无法 `checkpoint` | 启用 `graphics`/`codec`/`camera`/`bluetooth`/`usb`/`inference`/`fonts`、`--network host` 或含子容器时均拒绝；仅 `tpm` 支持热快照且绑定本机 KeyStore，见[契约与限制](../subsystems/kernel/checkpoint.md#契约与限制) |

## 加速推理、字体与 CA 证书

| 现象 | 检查与处理 |
|---|---|
| 推理报缺包或未走 NPU 加速 | `dev.asl.inference=true` 需装 `split_inference`；高通 QNN / 联发科 NeuroPilot 仅随独立分包下发，缺包或探针失败自动回退 NNAPI / CPU |
| 加载模型报符号链接错误或权限拒绝 | `repo.rs` 对 `/mnt/inference/models` 强制 `O_NOFOLLOW` 与越界检查，拒绝符号链接；请将真实模型与权重直接放入模型仓，见[宿主加速推理](../subsystems/inference/overview.md) |
| `dev.asl.ca-certs=true` 下部分工具报证书错 | `SSL_CERT_FILE` 覆盖 OpenSSL、Go、Rust 与 Python `ssl`；`apt`、`requests`、GnuTLS `git` 等需显式指定 `/mnt/asl/run/ssl/ca-certificates.crt`，见[CA 同步](../subsystems/kernel/assets-and-rootfs.md#系统与用户-ca-根证书只读同步) |
| 新装宿主 CA 后 `docker pull` 仍不信任 | 启用 `dev.asl.ca-certs=true` 的运行中容器会自动热更新 CA 束，但引擎只在启动 `dockerd` 时读取一次 `AndroidCAStore` 快照；变更宿主信任库后需重启应用或引擎才会对镜像拉取生效 |

## 文件和程序

| 现象 | 检查与处理 |
|---|---|
| 提示找不到程序或解释器 | `config.json` 在宿主机上，`root.path` 指向 Android 目录；核对目标程序是否存在、具备执行权限以及 ELF 加载器和依赖库完整 |
| x86 / x86_64 程序缺少共享库 | 被 Box64/Box32 包装的系统库由运行资源提供；未被包装的应用库需放进 rootfs，必要时用 guest 路径设置 `BOX64_LD_LIBRARY_PATH` |
| 文件显示 root 属主，但仍被拒绝 | guest 的 UID 0 不是 Android root；宿主身份、只读挂载与系统策略仍然生效，见 [decorfs 所有权与权限](../subsystems/decorfs/overview.md#所有权权限扩展属性与-inode-生命周期) |
| App 的 cache 目录内容消失 | 缓存目录可能被 Android 回收；持久输入应放在 `files/` 等调用方管理目录，并检查 `/data` 剩余空间 |
| 终端 ioctl 或窗口控制失败 | 当前保留真实宿主错误，不提供 TTY 降级，见[终端边界](../subsystems/kernel/capabilities.md#真实-pty-fd) |
| App 不在前台时容器明显变慢 | App 在前台时整棵 Employee 树位于 `top-app`，退后台后降到 `foreground` 或 `background`；可用 `adb shell cat /proc/<PID>/cpuset` 核对，见[调度组](../subsystems/process/architecture.md#调度组) |
| 未支持指令、信号或系统调用差异 | 先核对[当前限制](../architecture/overview.md#已知限制)与 [x86 / x86_64 兼容层](../subsystems/execution/x64-compat.md)，不要仅凭单次失败归因 |

## 提交问题时带上什么

| 信息 | 为什么需要 |
|---|---|
| 源码提交、APK 类型与 SHA-256 | 确认实际运行的产物；debug/release 性能不同 |
| 设备型号、Android API、页大小 | 定位平台能力与宿主限制 |
| 原命令、OCI 配置、程序与库的版本 | 重现输入；报告前删去其中的私密数据 |
| 完整退出码、stdout/stderr、最小复现步骤 | 区分启动失败、程序失败、超时和缺失输出 |

维护者的进一步验证入口见[测试](../testing/overview.md)。已有结论和未覆盖范围见[验收结果](../results/acceptance.md)。
