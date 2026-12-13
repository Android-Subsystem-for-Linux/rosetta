# 媒体、图形与平台能力缺口与后续优化路线（Agent 上下文）

本文件属于 `docs/todo/`，记录尚未落地的媒体/图形/平台级能力缺口、设计约束与真机验证盲区，供后续代理直接接手执行；实施完成或明确放弃后按仓库约定删除。

---

## 1. 音频采集 / 麦克风输入（`asl_input`）

### 现状与缺口
- `runtime/audio/native/` 目前仅实现回放输出（`asl_output` / `asl-oboe`，48 kHz `f32le` 立体声 + AAudio Fast Track），没有 PulseAudio source，也没有 Oboe 采集流。
- Android 清单（`app/src/main/AndroidManifest.xml`）当前未声明 `android.permission.RECORD_AUDIO`，亦无运行时权限请求流。

### 目标与设计要点
- **客体命名约束**：客体侧 PulseAudio source 节点名与描述统一采用 `asl_input` / `ASL Microphone`（禁止出现 `rosetta`）；`AudioRole` 保持单一常驻进程与单一全局 `pa_core`。
- **Oboe 采集管线**：在 `runtime/audio/native/src/` 中对称新增 `pa_source`（驱动 `asl-oboe`），格式优先 48 kHz 单声道/立体声 `f32le`（兼容 `s16le`），采用独立无锁 SPSC Ring 从 Oboe 输入回调（`Direction::Input`、`InputPreset::VoiceCommunication` 或 `Generic`、`PerformanceMode::LowLatency`）喂入 `rosetta-source` 线程。
- **零空闲开销**：必须与输出侧保持同样不变量——无客体录音流连接（`pa_source` 处于 `SUSPENDED`/`IDLE`）时彻底关闭 Oboe 输入流，不得常驻占用麦克风（避免 Android 12+ 持续显示系统绿色麦克风隐私指示灯与耗电）。
- **Android 权限与解耦**：`runtime/audio/android` 仅通过通用回调/状态暴露录音请求，由 `app` 侧在开启或首次录音前申请 `RECORD_AUDIO`（未授权时向 PulseAudio source 返回明确错误或静音失败状态，不崩溃、不越权）；可选关注蓝牙 SCO/LE Audio 路由切换时的 `onErrorAfterClose` 重建。

---

## 2. 硬件视频编码（V4L2 M2M / VA-API 编码）

### 现状与缺口
- 当前 `/dev/video0`（`runtime/core/sentry/pkg/sentry/extensions/v4l2/`）、`VideoServer`（`runtime/display/native/src/video/`）、`VideoDecoderHost`（`runtime/display/android/`）与 `asl_drv_video.so`（`guest/graphics/vaapi/`）仅支持硬件解码（H.264 / HEVC / VP9 → `NV12`/`P010` AHB）。
- 录屏、远程桌面串流（Sunshine/WebRTC）、视频转码（`ffmpeg -c:v h264_vaapi` / `h264_v4l2m2m`）仍只能走软件 CPU 编码（`libx264`）。

### 目标与设计要点
- **硬件编码器探测**：在 `runtime/display/native/src/probe/` 或 `runtime/display/android/` 启动探测时枚举非软件 `MediaCodec` 编码器（排除 `c2.android.*` / `OMX.google.*`），暴露 `HOST_CAP_VIDEO_ENCODE` 与支持的 profile（H.264 Main/High、HEVC Main，可选 AV1）。
- **输入零拷贝路径**：
  - V4L2 M2M / VA-API 编码输入（`NV12` / `RGBA` DMA-BUF）优先走 `MediaCodec.createInputSurface()`（EGLImage/GLES 或 Vulkan blit 到编码器 Surface）或直接 `ImageWriter` 零拷贝提交 AHB，避免把 1080p/4K YUV 从 GPU 回读到 CPU 再拷进 `ByteBuffer`。
  - 输出码流（Annex-B H.264/HEVC）经现有 `VideoServer` 协议回传给 Sentry V4L2 捕获队列（`V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE`），复用 UniFFI `0.33.0` 零拷贝缓冲区通道。
- **设备节点与 VA-API**：评估独立 `/dev/video1`（编码器节点，遵循 Linux V4L2 M2M 常规将 dec/enc 分离设备节点，避免 FFmpeg/GStreamer 对单节点双能力探测混乱）以及在 `asl_drv_video.so` 暴露 `VAEntrypointEncSlice` / `VAEntrypointEncSliceLP`（码率控制 CBR/VBR、关键帧间隔、B 帧配置）。
- **验证标准**：`ffmpeg -hwaccel vaapi -c:v h264_vaapi` 与 `h264_v4l2m2m` 1080p60 编码产出可被标准解码器无错回放，CPU 占用显著低于 `libx264`，多轮 open/encode/close 零 FD 泄漏。

---

## 3. 剩余真机验证盲区

下列实测覆盖缺口在当前 `22101317C`（Adreno 619，Vulkan 1.1.128）环境下尚未覆盖，后续具备条件时应补测并回填 `docs/results/`：

| 盲区项 | 需要验证的内容与验收指标 | 所需条件 |
| --- | --- | --- |
| **Vulkan 1.2+ / Mesa Zink 真机实测** | 验证 `HOST_CAP_ZINK=1` 路径：Mesa 26.3 Zink OpenGL 4.6（Core & Compat）、Vulkan ASG 吞吐、`glmark2-wayland`、`Xwayland` glamor + GLX DRI3、独占 KMS 桌面与复杂 3D 应用的实屏 FPS/CPU/PSS | 具备 Vulkan ≥ 1.2 且支持 `robustness2` / `timeline_semaphore` / `scalar_block_layout` / `transform_feedback` / `logicOp` 的 Android 真机（如 Adreno 7xx / Immortalis） |
| **蓝牙 / USB DAC 与闭环声学延迟** | 蓝牙 A2DP / LE Audio 与 USB-C DAC 路由切换、断连恢复、欠载计数、声学环回端到端延迟 | 蓝牙耳机 / USB DAC 设备 |
| **Guest PipeWire / ALSA 插件路径开销** | 对比原生 `libpulse`（`pacat`）、ALSA `pulse.conf` 与 Guest PipeWire `pulse-tunnel` 在 `memfd + srbchannel` 下的额外 CPU 与延迟 | 当前 22101317C 即可补测 |
| **重负载真实桌面应用与 Box64 x64 3D 压力** | Firefox / Chromium / VS Code / LibreOffice 长时间交互帧率、PSS 峰值、OOM/FD 稳定性；Box64 x86_64 3D 应用（GL/GLES/Vulkan）经 `/mnt/asl/opt/graphics/lib/xta64/` 隔离后的端到端帧率与正确性基线 | 含浏览器/x64 3D 测试件的桌面镜像 + 真机长稳测试 |
