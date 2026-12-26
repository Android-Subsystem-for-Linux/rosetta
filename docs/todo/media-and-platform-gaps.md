# 剩余真机验证盲区（Agent 上下文）

本文件属于 `docs/todo/`，记录当前已在代码中落地或受测试设备条件限制、尚待在对应真机上补齐实测数据并回填 `docs/results/` 的验证项；全部补测完成后按仓库约定删除。

| 盲区项 | 需要验证的内容与验收指标 | 所需条件 |
| --- | --- | --- |
| **Vulkan 1.2+ / Mesa Zink 真机实测** | 验证 `HOST_CAP_ZINK=1` 路径：Mesa 26.3 Zink OpenGL 4.6（Core & Compat）、Vulkan ASG 吞吐、`glmark2-wayland`、`Xwayland` glamor + GLX DRI3、独占 KMS 桌面与复杂 3D 应用的实屏 FPS/CPU/PSS | 具备 Vulkan ≥ 1.2 且支持 `robustness2` / `timeline_semaphore` / `scalar_block_layout` / `transform_feedback` / `logicOp` 的 Android 真机（如 Adreno 7xx / Immortalis） |
| **麦克风采集（`asl_input`）真机闭环** | `pactl info` 默认源 `asl_input`、未授权立刻 `Access denied` 且不影响 `asl_output.monitor`、授权后 `parec`/`arecord`/`pw-record` 录音质量与延迟、停录 0 ms 熄灭绿点、后台 5 s 降级宽限与 Supervisor 重启 FGS 租约自动恢复 | 任意 Android 10–16 真机 |
| **独立 `CodecRole` 与硬编/VA-API 真机闭环** | 无头 `dev.asl.codec=true` 下 `/dev/video32` & `/dev/video33` 1080p60 硬编 PSNR/CPU 卸载、无硬件编解码器设备 `dev.asl.graphics=true` 静默正常启动、`ffmpeg -hwaccel vaapi ... -c:v h264_vaapi` 与 Wayland 桌面零拷贝录屏 | 任意具备硬件 H.264/HEVC 编解码器的 Android 真机 |
| **摄像头（`CameraRole`）真机闭环** | `v4l2-ctl --list-devices` 零开镜列表、CPU `MMAP`（`NV12`/`YU12`/`YUYV` 旋转与前摄镜像）、`HW_AHB` 零拷贝预览与 `v4l2src io-mode=dmabuf ! v4l2h264enc` 录制、停流立即熄灭摄像头绿点、60 s 空闲退出与 `open()` 自愈 | 任意具备前后摄像头的 Android 真机 |
| **蓝牙 / USB DAC 与闭环声学延迟** | 蓝牙 A2DP / LE Audio 与 USB-C DAC 路由切换、断连恢复、欠载计数、声学环回端到端延迟 | 蓝牙耳机 / USB DAC 设备 |
| **Guest PipeWire / ALSA 插件路径开销** | 对比原生 `libpulse`（`pacat`）、ALSA `pulse.conf` 与 Guest PipeWire `pulse-tunnel` 在 `memfd + srbchannel` 下的额外 CPU 与延迟 | 当前真机即可补测 |
| **重负载真实桌面应用与 Box64 x64 3D 压力** | Firefox / Chromium / VS Code / LibreOffice 长时间交互帧率、PSS 峰值、OOM/FD 稳定性；Box64 x86_64 3D 应用（GL/GLES/Vulkan）经 `/mnt/asl/opt/graphics/lib/xta64/` 隔离后的端到端帧率与正确性基线 | 含浏览器/x64 3D 测试件的桌面镜像 + 真机长稳测试 |
| **原生 ARM64 Wine 11 端到端容器自检与 Vulkan 1.3+ 图形栈（DXVK 2.7.1 / VKD3D-Proton 3.2）真机实测** | 构建 `tests/wine`（`rosetta-wine:latest`）并实跑 `//tests/device -- wine`：核对 `asl.xtajit64.dll` / `asl.xtajit.dll` 加载、`/dev/ntsync` FD、`smoke_{x64,x86}.exe`、Wine Mono `11.3.0`、Wine Gecko `2.47.4`、`winevulkan`、DXVK `2.7.1`（D3D8/9/10/11 及离屏像素回读）与 VKD3D-Proton `3.2`（D3D12），以及 Vulkan 1.1–1.2 降档至 DXVK `1.10.3`；后续跟踪 DXVK 3.x（Vulkan 1.4+） | 具备 Vulkan ≥ 1.3 的 Android 真机（如 Adreno 7xx / Immortalis）及可用容器网络（构建期拉取 Debian / 上游 release 归档） |
