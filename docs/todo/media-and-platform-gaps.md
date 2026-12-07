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

## 3. 16 KiB 系统页大小内核运行期支持（`shim` & Sentry）

### 现状与缺口
- 目前所有 Android 原生 `.so`（包括 `libgfxstream_backend.so`、`librosetta_display.so`、`librosetta_audio.so`、PulseAudio 系列等）均已通过 Bazel `elf_audit_test` 满足 ELF `PT_LOAD` 16 KiB 页对齐要求，可安装到 16 KiB 页 Android 15+ 设备。
- 但运行期内核侧（`runtime/core/sentry/` 与 `runtime/core/shim/`）仍有多处以 4 KiB 宿主页为假设的硬编码或对齐假设：
  - gVisor `hostarch.PageSize` 默认 4096 字节，涉及 `mmap`/`mprotect`/`munmap` 映射粒度、systrap stub 共享内存页布局、`decorfs` 文件页映射与 `memfd` 对齐；
  - `runtime/core/shim/` 中的 DBT 代码缓存页分配、信号栈、guard page、只读/可执行切换（`mprotect`）与持久缓存块对齐需核对 `sysconf(_SC_PAGESIZE)` == 16384 时的行为。

### 调研与落地方向
- 审计 `runtime/core/shim/` 与 `runtime/core/sentry/` 中全部 `4096` / `0x1000` / `PageSize` 依赖，区分“Linux 客体逻辑页（4 KiB，x86_64/arm64 ABI 与 ELF 段映射要求）”与“Android 宿主内核页（16 KiB，`mmap`/`mprotect` 硬件粒度）”。
- 针对客体 4 KiB 页映射在 16 KiB 宿主内核上的不匹配（例如 ELF `p_vaddr` 与 `p_offset` 4 KiB 对齐但非 16 KiB 对齐），制定清晰策略：宿主侧匿名拷贝或对齐切片映射 + 精细权限合集，并核对 gVisor 上游 ARM64 16 KiB 页支持进展与 systrap stub 布局调整。
- 在 Android 15+ 16 KiB 页模拟器（`android-35` / `android-36` `16k` system image）或 16 KiB 真机上跑通 `boot_test`、核心容器启动与 ARM64 upstream syscall baseline 验收。

---

## 4. GLES 大纹理上传与嵌套桌面 `virtio-gpu-pipe` 1 MiB 分片瓶颈

### 现状与实测数据
- 真机离屏对照（Kirin 980 / Mali-G76）：纹理常驻时客体 GLES/MobileGlues 仅为原生 1.8–2.1×，但每批重传 4 MiB RGBA8 纹理时跃升至 **9.90×**（28.49 ms vs 原生 2.88 ms）。
- 真机嵌套桌面实测（Redmi 22101317C / Adreno 619）：直连 2D `wl_shm` 1080p VSYNC 达 **117.0 FPS**，而在嵌套 `labwc 0.7.1` 下仅 **56.6–58.1 FPS**（p50 ~17.1–17.5 ms），瓶颈在于 `wlroots` 每帧经 `glTexSubImage2D` 通过 `virtio-gpu-pipe` 上传 ~8 MiB 像素（单次提交受限于 pipe 1 MiB 分片 + 客体拷贝 + 多次 `SOCK_SEQPACKET` Kumquat 往返）。
- 已知约束（见 `docs/subsystems/media/architecture.md`）：直接把 GLES 切到上游 `virtio-gpu-asg` 存在同步回读（`glReadPixels`/`glFinish`）竞态、频繁 `eglMakeCurrent` 停顿与 Android EGL-on-EGL 刷出顺序假设风险；而 Vulkan/Zink 已在 `libasl-vulkan.so` 内使用 Vulkan ASG。

### 候选优化方向（需按 `docs/testing/performance.md` 同层归因后择优）
1. **PBO / 共享内存零拷贝上传通道（首选低风险方向）**：评估在 `gfxstream` GLES 客体编码器中对大尺寸 `glTexImage2D`/`glTexSubImage2D` 启用共享 blob / `DMA-BUF` / PBO 映射传输，避开 `virtio-gpu-pipe` 1 MiB 串行切片拷贝，同时保留命令流同步语义不变。
2. **增大或流水线化 `virtio-gpu-pipe` 传输块**：剖析 `3rdparty/gfxstream` 客体 `VirtioGpuPipeStream` 写缓冲大小与 Sentry `virtgpu` `EXECBUFFER` 单次拷贝/分片开销，量化增大单次写入 chunk（如 4–8 MiB 或共享 memfd 承载大 payload）的端到端收益。
3. **修复并验证 GLES ASG（高收益但需深改上游）**：仅在明确复现并根治多线程 `labwc` + `glReadPixels`/`eglMakeCurrent` 死锁与刷出边界后才考虑切换。
4. **嵌套合成器侧 DMA-BUF 零拷贝**：确认 `wlroots`/GTK/Qt 客户端在可能时走 `zwp_linux_dmabuf_v1` 而非 `wl_shm`（3D/视频客户端已零拷贝；仅纯 CPU 渲染 2D 客户端走 `glTexSubImage2D`）。

---

## 5. Android 平板 / 桌面多窗口映射（WSLg 风格按 `xdg_toplevel` 拆分窗口）

### 现状与缺口
- 当前 `DisplayActivity` 是单一全屏 Activity，承载容器的整块虚拟屏幕（`ASL-1`）；直连多窗口或完整桌面只能在单屏内平铺或通过嵌套合成器（`labwc`）管理窗口，尚未利用 Android 平板/折叠屏/桌面模式（Freeform / Multi-Window）的原生多窗口能力。

### 目标与设计要点
- **模式共存**：保留现有“单屏虚拟桌面”模式（手机与嵌套 `labwc` 桌面主路径），在平板/桌面模式（或显式开关）下提供“无根多窗口模式（WSLg / ChromeOS Sommelier 风格）”。
- **按 `xdg_toplevel` 映射 Android Activity / Surface**：
  - 在 `runtime/display/native/src/wayland/` 扩展多输出或每 `xdg_toplevel` 独立 `Presenter` / `Surface` 绑定（而非只绑定单一 `ANativeWindow`）；
  - `DisplayRole` 通过 UniFFI 通知 Android 侧每个 `xdg_toplevel` 的创建/标题/几何/最小化/最大化/关闭事件，由 `app` 侧拉起对应 `FLAG_ACTIVITY_LAUNCH_ADJACENT` / Freeform `DisplayWindowActivity` 并附着各自的 `SurfaceControl` 子树；
  - `xdg_popup`（菜单/下拉框/Tooltip）需正确映射为父窗口相对坐标上的 Android `PopupWindow` 或同窗口 Overlay 层，避免被系统裁剪。
- **输入焦点与剪贴板/IME**：焦点切换由 Android `onWindowFocusChanged` 驱动 `wl_keyboard.enter`/`leave` 与 `xdg_toplevel.configure(activated)`，多窗口共享同一 `wl_seat`、剪贴板与 `DisplayInputConnection` IME。

---

## 6. 剩余真机验证盲区

下列实测覆盖缺口在当前 `22101317C`（Adreno 619，Vulkan 1.1.128，`rosetta_debug.apk`）环境下尚未覆盖，后续具备条件时应补测并回填 `docs/results/`：

| 盲区项 | 需要验证的内容与验收指标 | 所需条件 |
| --- | --- | --- |
| **Release APK 完整实屏基线** | 同机同负载对比 `rosetta_release.apk`（全量 `-c opt` + R8 + Baseline Profile）与 `rosetta_debug.apk`：图形 2D/3D FPS、Sentry / `DisplayRole` / `AudioRole` CPU%、冷启动耗时与内存（当前 `docs/results/graphics-and-desktop.md` 与 `docs/results/audio.md` 均注明为 debug APK） | 当前 22101317C 即可复测（装 `rosetta_release.apk`） |
| **Vulkan 1.2+ / Mesa Zink 真机实测** | 验证 `HOST_CAP_ZINK=1` 路径：Mesa 26.3 Zink OpenGL 4.6（Core & Compat）、Vulkan ASG 吞吐、`glmark2-wayland`、`Xwayland` glamor + GLX DRI3、桌面合成器与复杂 3D 应用的实屏 FPS/CPU/PSS | 具备 Vulkan ≥ 1.2 且支持 `robustness2` / `timeline_semaphore` / `scalar_block_layout` / `transform_feedback` / `logicOp` 的 Android 真机（如 Adreno 7xx / Immortalis） |
| **蓝牙 / USB DAC 与闭环声学延迟** | 蓝牙 A2DP / LE Audio 与 USB-C DAC 路由切换、断连恢复、欠载计数、声学环回端到端延迟 | 蓝牙耳机 / USB DAC 设备 |
| **Guest PipeWire / ALSA 插件路径开销** | 对比原生 `libpulse`（`pacat`）、ALSA `pulse.conf` 与 Guest PipeWire `pulse-tunnel` 在 `memfd + srbchannel` 下的额外 CPU 与延迟 | 当前 22101317C 即可补测 |
| **重负载真实桌面应用与 Box64 x64 3D 压力** | Firefox / Chromium / VS Code / LibreOffice 长时间交互帧率、PSS 峰值、OOM/FD 稳定性；Box64 x86_64 3D 应用（GL/GLES/Vulkan）经 `/mnt/asl/opt/graphics/lib/xta64/` 隔离后的端到端帧率与正确性基线 | 含浏览器/x64 3D 测试件的桌面镜像 + 真机长稳测试 |
