# 排查运行问题

[文档目录](../README.md) · [运行指南](running.md) · [已知限制](../architecture/overview.md#已知限制) · [术语表](glossary.md)

**排查时先确定失败发生在哪个阶段，再看对应模块的日志；务必保留完整命令、退出码和 stderr，没有明确返回退出码时不能当作成功。**

```mermaid
flowchart TD
    Start["命令或界面异常"] --> Connect{"adb 可见设备 / App 能打开？"}
    Connect -->|否| Device["检查设备序列号、USB 调试与授权"]
    Connect -->|是| Service{"Supervisor / Engine 已就绪？"}
    Service -->|否| UI["打开已安装 App，查看启动错误卡或 logcat"]
    Service -->|是| Domain{"失败属于哪一域？"}
    Domain -->|"运行/文件/网络"| Input["核对 rootfs、权限、网络模式与已知限制"]
    Domain -->|"显示/媒体"| Media["核对 dev.asl.* 标签、权限/FGS 与驱动探测"]
    Domain -->|"蓝牙/USB/vTPM"| Dev["核对系统权限、硬件开关与快照限制"]
    Domain -->|"推理/字体/CA"| InfCa["核对 Split 安装、后端探针、模型路径与 CA 快照"]
```

---

## 连接、启动与容器引擎

| 现象 | 检查与处理 |
|---|---|
| 多设备时连错目标或报未知选项 | 在二级子命令前加上 `--device <序列号>`（优先级高于 `ANDROID_SERIAL`）；参数顺序不确定的话，用 `devtools --help` 核对 |
| CLI 等待前台服务或被系统拒绝 | 先正常打开一次 App 主界面；部分手机系统（ROM）限制应用在冷后台直接启动前台服务（FGS） |
| 报 `FeatureNotInstalledException` | 缺少对应的动态分包（`graphics`/`audio`/`codec`/`camera`/`bluetooth`/`tpm`/`inference*`/`devtools`）；可改安装单体包，或用 `--splits --features=...` 补装所需分包 |
| 安装 APK 后容器消失 | 包管理器覆盖安装会重启应用；部署前先停止容器 |
| 命令中途断线 | 首次业务 `Start` 发出去后不会自动重试，避免重复启动容器；请先用 `list` 或 `state` 核对当前状态，见[DevTools 协议](../subsystems/devtools/protocol.md) |
| 启动页超时（45 s）或弹错误卡 | 展开错误卡复制原始异常信息，重点排查 `engine`/`:webui` 启动、本地随机端口与 `rosetta_gate` 鉴权以及 `/data` 剩余空间 |
| 镜像拉取失败或 `docker --context asl` 断连 | 点底部状态栏「引擎」进入「设置 → Docker 引擎」查 `daemon.json` 镜像源与联网/VPN 规则；重启宿主机 `devtools docker` 重建转发 |
| 切回 App 后 WebView 短暂模糊或重载 | Android 在后台回收了渲染进程，App 会自动用模糊底图平滑重建；恢复失败时点重试即可，后台容器不受影响 |

---

## 图形显示、编解码与媒体

| 现象 | 检查与处理 |
|---|---|
| 容器列表无「打开显示器」入口 | 容器须带 `--label dev.asl.graphics=true`（且已装 `split_graphics`） |
| 进入显示页黑屏 | 宿主本身不内置 Wayland 合成器；请确认容器内已启动 DRM/KMS 桌面或合成器（例如 `asl-desktop-session`） |
| 特定设备 HWC Overlay 异常 | 执行 `adb shell setprop debug.asl.presenter egl` 临时切到 Tier 2 GLES 合成做对照，清空属性恢复默认 |
| `ASL_GL_BACKEND=zink` 或自定义驱动拒绝启动 | Zink 要求手机硬件 Vulkan ≥ 1.1 且满足必需特性；自定义驱动路径无效或未实际加载成功时会直接报错、不退回默认驱动，见[客体渲染栈](../subsystems/graphics/rendering.md) |
| 缺少 `/dev/video32` / `/dev/video33` 或无头 VA-API 不可用 | 确认已设 `dev.asl.codec=true` 且手机具备对应硬件编解码器（不会退回软件编解码）；无头模式没有 DRM 节点，请直接使用 V4L2 M2M，见[硬件编解码](../subsystems/media/codec.md) |
| 无 `/dev/video0..N` 或 `STREAMON` 报 `-EACCES` | 确认已设 `dev.asl.camera=true`、已授予 `CAMERA` 权限，且满足 Android 11+ 的 `camera` 前台服务条件；`HW_AHB` 活跃流不允许 `mmap()`（要在 CPU 侧读像素请用 `MMAP` 模式或非 `NV12` 格式） |
| 播放无声、被中断或录音报 `Access denied` | 确认已设 `dev.asl.audio=true` 且 `PULSE_SERVER` 正常；被中断请检查系统音频焦点冲突；录音需要 `RECORD_AUDIO` 权限且满足 `microphone` 前台服务条件 |

---

## 外设、推理、证书与程序文件

| 现象 | 检查与处理 |
|---|---|
| 蓝牙 `EAFNOSUPPORT` / `EOPNOTSUPP` | 确认已设 `dev.asl.bluetooth=true`（共享网络子容器不支持）、手机蓝牙已打开且已授蓝牙权限；不支持原始 HCI 与 A2DP/HFP，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| USB 不可见或打开报 `EACCES`/`EBUSY` | 确认已设 `dev.asl.usb=true`（共享网络子容器不支持），并在手机屏幕上确认逐设备授权弹窗；内核占用接口的解绑受 OEM SELinux 策略限制，见[USB 直通](../subsystems/devices/usb.md) |
| 无法 `checkpoint` | 容器快照（checkpoint）只支持普通容器和只开了 `tpm` 的容器；如果开启了显卡、音频、摄像头、蓝牙、USB 等其他硬件扩展，或者使用了 `--network host`、多容器共享沙箱，都不支持快照，见[Checkpoint 限制](../subsystems/kernel/checkpoint.md#契约与限制) |
| 推理缺包、未走 NPU 或模型加载拒绝符号链接 | 需要安装 `split_inference` 及对应厂商分包（没有对应 NPU 硬件时会自动退回 NNAPI 或 CPU）；`/mnt/inference/models` 强制开启 `O_NOFOLLOW`、拒绝符号链接，见[宿主加速推理](../subsystems/inference/overview.md) |
| `dev.asl.ca-certs` 下个别工具报证书错或 `docker pull` 未生效 | `apt`、`requests` 和 GnuTLS 版 `git` 需要显式指向 `/mnt/asl/run/ssl/ca-certificates.crt`；手机新增 CA 后运行中容器会自动热更新，但容器引擎拉取镜像要重启应用后才生效 |
| 找不到程序/解释器或 x86/x64 缺库 | `root.path` 填的是 Android 设备路径，请确认程序与依赖库都已放到位；x86/x64 库按 `LD_LIBRARY_PATH` > `BOX64_LD_LIBRARY_PATH` > 容器自有库 > `/mnt/asl/opt/xta64/{x64lib,x86lib}` 顺序解析，未被 Box64 包装的私有库放进 rootfs 并按需设置 `BOX64_LD_LIBRARY_PATH` |
| x86/x64 或 Wine 多线程偶发数据竞争 / 初始化报 `STATUS_INVALID_PARAMETER` | Linux 依赖强内存序的无锁程序可设 `BOX64_DYNAREC_STRONGMEM=2`（或 `3`）；Wine 默认启用 `ScalarTso`/`StoreRelease`，可按需设 `ASL_XTA64_TSO=3`（或 `0` 做对照）。注意 Wine 显式传入超出 `0..3` 的 `ASL_XTA64_TSO` 或非 `0\|1` 的 `ASL_XTA64_DISABLE_AVX` 会直接以 `STATUS_INVALID_PARAMETER` 失败，不做静默回退 |
| x86/x64 或 Wine 程序因 AVX/AVX2 路径触发异常 | Linux 可设 `BOX64_AVX=0`、Wine 可设 `ASL_XTA64_DISABLE_AVX=1` 关闭 AVX/XSAVE 特性广告以回退 SSE 路径定位排查 |
| root 属主仍报权限拒、缓存消失、TTY 报错或退后台变慢 | 容器内的 `uid 0` 并不是 Android 宿主 root；持久化数据不要放进 `cache/` 目录；宿主拒绝的 TTY ioctl 会直接报错不做降级；退后台后调度组从 `top-app` 降级属于 Android 正常策略，见[调度组](../subsystems/process/architecture.md#调度组) |

---

## 提交问题时附上

| 信息 | 用途 |
|---|---|
| 源码提交、APK 变体（debug/release）与 SHA-256 | 锁定实际运行产物 |
| 设备型号、Android API 与 `getconf PAGE_SIZE` | 定位平台与页大小条件 |
| 原命令、脱敏后的 OCI/Docker 参数与程序版本 | 最小可复现输入 |
| 完整退出码、stdout/stderr 与相关 `logcat` 片段 | 区分启动、执行与宿主拒绝 |

更多验证入口见[测试索引](../testing/overview.md)，现行覆盖与已知限制见[验收结果](../results/acceptance.md)。
