# 排查运行问题

[文档目录](../README.md) · [运行指南](running.md) · [已知限制](../architecture/overview.md#已知限制) · [术语表](glossary.md)

**先定位失败阶段，再查看对应域日志；保留完整命令、退出码与 stderr，无退出结果不可判作成功。**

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
| 多设备时连错目标或报未知选项 | 在二级命令前传 `--device <序列号>`（优先于 `ANDROID_SERIAL`）；用 `devtools --help` 核对参数顺序 |
| CLI 等待前台服务或被系统拒绝 | 先正常打开一次 App 主界面；部分 ROM 限制冷后台启动 FGS |
| 报 `FeatureNotInstalledException` | 缺少对应 Split（`graphics`/`audio`/`codec`/`camera`/`bluetooth`/`tpm`/`inference*`/`devtools`）；改装单包或用 `--splits --features=...` 补装 |
| 安装 APK 后容器消失 | 包管理器覆盖安装会重启应用；部署前先停止容器 |
| 命令中途断线 | 首次业务 `Start` 发送后不自动重放，先用 `list`/`state` 核对状态，见[DevTools 协议](../subsystems/devtools/protocol.md) |
| 启动页超时（45 s）或弹错误卡 | 展开错误卡复制原始异常，排查 `engine`/`:webui` 启动、随机回环端口与 `rosetta_gate` 鉴权及 `/data` 剩余空间 |
| 镜像拉取失败或 `docker --context asl` 断连 | 点底部状态栏「引擎」进入「设置 → 容器引擎」查 `daemon.json` 镜像源与联网/VPN 规则；重启宿主机 `devtools docker` 重建转发 |
| 切回 App 后 WebView 短暂模糊或重载 | Android 后台回收了渲染进程，App 自动模糊铺底恢复；失败时点重试即可，不影响后台容器 |

---

## 图形显示、编解码与媒体

| 现象 | 检查与处理 |
|---|---|
| 容器列表无「打开显示器」入口 | 容器须带 `--label dev.asl.graphics=true`（且已装 `split_graphics`） |
| 进入显示页黑屏 | 宿主不内置 Wayland 合成器；确认容器内已启动 DRM/KMS 桌面或合成器（如 `asl-desktop-session`） |
| 特定设备 HWC Overlay 异常 | 执行 `adb shell setprop debug.asl.presenter egl` 切 Tier 2 GLES 合成对照，清空属性恢复默认 |
| `ASL_GL_BACKEND=zink` 或自定义驱动拒绝启动 | Zink 要求硬件 Vulkan ≥ 1.1 且满足必需特性，自定义驱动路径无效或未实际加载直接报错不回退，见[客体渲染栈](../subsystems/graphics/rendering.md) |
| 缺少 `/dev/video32` / `/dev/video33` 或无头 VA-API 不可用 | 确认 `dev.asl.codec=true` 且宿主具备硬件编解码器（拒绝软件回退）；无头模式无 DRM 节点，请直用 V4L2 M2M，见[硬件编解码](../subsystems/media/codec.md) |
| 无 `/dev/video0..N` 或 `STREAMON` 报 `-EACCES` | 确认 `dev.asl.camera=true`、已授 `CAMERA` 权限且满足 Android 11+ `camera` FGS 前台条件；`HW_AHB` 活跃流禁止 `mmap()`（需 CPU 读像素请用 `MMAP` 或非 `NV12`） |
| 播放无声、被中断或录音报 `Access denied` | 确认 `dev.asl.audio=true` 与 `PULSE_SERVER`；检查音频焦点冲突；录音需 `RECORD_AUDIO` 权限且满足 `microphone` FGS 条件 |

---

## 外设、推理、证书与程序文件

| 现象 | 检查与处理 |
|---|---|
| 蓝牙 `EAFNOSUPPORT` / `EOPNOTSUPP` | 确认 `dev.asl.bluetooth=true`（不支持子容器）、系统蓝牙已开且已授权；原始 HCI 与 A2DP/HFP 不支持，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| USB 不可见或打开报 `EACCES`/`EBUSY` | 确认 `dev.asl.usb=true`（不支持子容器）并在手机屏确认逐设备授权弹窗；内核占用接口的解绑受 OEM SELinux 约束，见[USB 直通](../subsystems/devices/usb.md) |
| 无法 `checkpoint` | 启用除 `tpm` 外的硬件扩展、`--network host` 或多容器沙箱均不支持，见[Checkpoint 限制](../subsystems/kernel/checkpoint.md#契约与限制) |
| 推理缺包、未走 NPU 或模型加载拒符链 | 需装 `split_inference` 及对应厂商分包（无对应硬件自动回退 NNAPI/CPU）；`/mnt/inference/models` 强制 `O_NOFOLLOW` 拒绝符号链接，见[宿主加速推理](../subsystems/inference/overview.md) |
| `dev.asl.ca-certs` 下个别工具报证书错或 `docker pull` 未生效 | `apt`/`requests`/GnuTLS `git` 须显式指向 `/mnt/asl/run/ssl/ca-certificates.crt`；宿主新增 CA 后运行中容器热更新，但引擎拉取镜像需重启应用刷新 |
| 找不到程序/解释器或 x86/x64 缺库 | `root.path` 为 Android 路径，确认程序与依赖完整；未包装的 x86/x64 库放进 rootfs 并按需设 `BOX64_LD_LIBRARY_PATH` |
| root 属主仍报权限拒、缓存消失、TTY 报错或退后台变慢 | guest UID 0 非 Android root；持久数据勿放 `cache/`；TTY 不降级；退后台调度组由 `top-app` 降级属 Android 正常策略，见[调度组](../subsystems/process/architecture.md#调度组) |

---

## 提交问题时附上

| 信息 | 用途 |
|---|---|
| 源码提交、APK 变体（debug/release）与 SHA-256 | 锁定实际运行产物 |
| 设备型号、Android API 与 `getconf PAGE_SIZE` | 定位平台与页大小条件 |
| 原命令、脱敏后的 OCI/Docker 参数与程序版本 | 最小可复现输入 |
| 完整退出码、stdout/stderr 与相关 `logcat` 片段 | 区分启动、执行与宿主拒绝 |

更多验证入口见[测试索引](../testing/overview.md)，现行覆盖与已知限制见[验收结果](../results/acceptance.md)。
