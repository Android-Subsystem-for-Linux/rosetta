# 剩余真机验证盲区（Agent 上下文）

本文件属于 `docs/todo/`，记录当前已在代码中落地、但受测试设备条件限制，尚待在对应真机上补齐实测数据并回填到 `docs/results/` 的验证项；全部补测完成后按仓库约定删除。

| 盲区项 | 需要验证的内容与验收指标 | 所需条件 |
| --- | --- | --- |
| **麦克风采集（`asl_input`）真机闭环** | 验证 `pactl info` 默认源是否为 `asl_input`；未授录音权限时是否立刻返回 `Access denied` 且不影响 `asl_output.monitor`；授权后用 `parec`/`arecord`/`pw-record` 测录音质量与延迟；验证停录后 0 ms 熄灭系统绿点、退后台 5 s 降级宽限，以及 Supervisor 重启后 FGS 租约自动恢复 | 任意 Android 10–16 真机 |
| **摄像头（`CameraService`）真机闭环** | 验证 `v4l2-ctl --list-devices` 列出设备时不打开相机；测试 CPU `MMAP`（`NV12`/`YU12`/`YUYV` 旋转与前摄镜像）、`HW_AHB` 零拷贝预览和 `v4l2src io-mode=dmabuf ! v4l2h264enc` 录制；验证停流后立刻熄灭摄像头绿点、空闲 60 s 自动退出及下次 `open()` 自愈 | 任意具备前后摄像头的 Android 真机 |
| **蓝牙 / USB DAC 与闭环声学延迟** | 测试蓝牙 A2DP / LE Audio 与 USB-C DAC 路由切换、断连恢复、欠载计数，以及端到端声学环回延迟 | 蓝牙耳机 / USB DAC 设备 |
| **Guest PipeWire / ALSA 插件路径开销** | 对比原生 `libpulse`（`pacat`）、ALSA `pulse.conf` 与 Guest PipeWire `pulse-tunnel` 在 `memfd + srbchannel` 模式下的额外 CPU 占用与延迟 | 当前真机即可补测 |
| **原厂 Vulkan 1.3+ 驱动 Wine E2E 实测** | Honor 20 Pro（`YAL-AL10`，Kirin 980 / Mali-G76，Android 10 / API 29）已借助内置驱动 `builtin:panvk-bifrost`（Vulkan `1.3.368` 零拷贝）完成 DXVK `3.2.1`（`auto` 命中档位 `3`、`d3d9`/`d3d11` `rgba=[51,102,153,255]`）与 VKD3D-Proton `3.2`（`create_hr=0x00000000`）双架构端到端验收；还需要在自带原厂 Vulkan 1.3+ 驱动（不靠内置驱动注入）的设备上复验相同的 `d3d9`/`d3d11`/`d3d12` 链路 | 自带原厂 Vulkan ≥ 1.3 且支持 `storageBuffer{8,16}BitAccess` 等 3.x 必选特性的 Android 真机（如 Adreno 7xx / Immortalis） |
