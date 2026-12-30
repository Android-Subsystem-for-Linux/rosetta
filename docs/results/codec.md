# 硬件视频编解码与零拷贝录屏实测

[文档目录](../README.md) · [硬件编解码架构](../subsystems/media/codec.md) · [GPU 基准](gpu.md) · [桌面与长稳实测](desktop.md) · [音频实测](audio.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / Qualcomm Venus，Android 14）上，独立单例 `CodecService` 实测 1080p60 硬件解码达 171 FPS（`PSNR=inf`），无头 `/dev/video33` 硬编达 52.15 / 47.92 FPS（客体 CPU 较软编降 13.0× / 30.0×），VA-API 同进程 0 跳转码达 34.14 / 37.15 FPS。** Phosh KMS 零拷贝录屏达 92.32 FPS（V4L2）/ 30.66 FPS（VA-API），全路径退出后 `EGL mtrack` 泄漏 `+0 KiB`，且缺装 `split_codec` 时 `dev.asl.graphics=true` 静默正常启动。

---

## 1. 硬件视频解码（`/dev/video32` V4L2 M2M / VA-API）

条件：Redmi 22101317C（API 34，Qualcomm Venus `c2.qti.{avc,hevc,vp9}.decoder`），提交 `867d03a8`（V4L2 M2M / VA-API 解码通路未变动），`rosetta-debug.apk`，ARM64 8 核，1080p60 码流（H.264 / HEVC / VP9）。

| 测试项 | 结果 | 实测指标 |
|---|---|---|
| V4L2 M2M & VA-API 1080p60 精度（8 路 × 60 帧） | **8 / 8 PASS** | 全部 **`PSNR=inf`**（与 FFmpeg 软解逐比特一致） |
| 300 帧 HEVC / H.264 High CPU 卸载（`ffmpeg -f null -`） | **~2.5× / ~1.7–2.2× 降低** | HEVC 软解 CPU 18.02 s vs VA-API **7.10 s**；H.264 软解 11.53 s vs VA-API **6.83 s** |
| V4L2 M2M 零拷贝纯解码吞吐（59 帧 1080p H.264） | **171 FPS** | 耗时 0.345 s |
| 130× 连续 open/decode/close 压测 | **PASS** | 100 轮耗时 16.22 s，FD 收敛无泄漏 |

---

## 2. 无头硬编（`/dev/video33`）与 VA-API 0 跳转码（Release APK）

条件：Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Qualcomm Venus `c2.qti.{avc,hevc}.encoder` + `c2.qti.{avc,hevc,vp9}.decoder`，Android 14 / API 34），`rosetta-release.apk`（`debuggable=false`，`cmd package compile -m speed -f`，ARM64 8 核，基于提交 `88b0d0f7` 并合入 `CodecService` 色彩 dataspace、`priority=1`、`encMinCaptureBufs=16`、`RGBA32`/`RGBX32` 与 0 跳裁切修复）。输入为 1080p60 300 帧（5 s、`testsrc2`、`8 Mbps`、`GOP=60`），默认 FFmpeg 命令（无 `-num_capture_buffers` 覆盖），对照同机同容器 FFmpeg 软编（`libx264`/`libx265`）；硬件 Surface 编码器按 BT.601 Limited 转换并如实标注 `smpte170m/tv` VUI，RGB PSNR 将源按源色域、编码输出按其内嵌 `smpte170m` VUI 同转 `rgb24` 后测算。

| 场景与路径 | 帧数 | 墙钟 / 帧率 | 码率 | RGB PSNR | 客体 CPU（`user+sys`） | 宿主 CPU（Sentry / QTI C2 / Codec） | `CodecService` 峰值 PSS / `EGL mtrack`（退出净增） |
|---|---:|---|---:|---:|---|---|---|
| 无头 `h264_v4l2m2m`（1080p60 NV12） | 300/300 | **5.75 s（52.15 FPS）** | 7.81 Mbps | **31.50 dB** | **4.87 s（87%）** | 3.29 s / 2.69 s / 2.43 s | 75.6 MiB / 16.0 MiB（**`+0 KiB`**） |
| 无头 `hevc_v4l2m2m`（1080p60 NV12） | 300/300 | **6.26 s（47.92 FPS）** | 7.68 Mbps | **31.29 dB** | **4.96 s（81%）** | 3.48 s / 2.73 s / 2.39 s | 84.0 MiB / 24.0 MiB（**`+0 KiB`**） |
| 对照：软编 `libx264 ultrafast`（raw NV12） | 300/300 | 4.43 s（67.71 FPS） | 8.37 Mbps | — | 22.85 s（538%） | — | — |
| 对照：软编 `libx264 veryfast`（raw NV12） | 300/300 | 10.82 s（27.73 FPS） | 8.08 Mbps | — | 63.28 s（595%） | — | — |
| 对照：软编 `libx265 ultrafast`（raw NV12） | 300/300 | 22.26 s（13.48 FPS） | 8.45 Mbps | — | 148.53 s（672%） | — | — |
| VA-API 0 跳 H.264→H.264（`1920×1080`） | 300/300 | **8.79 s（34.14 FPS）** | 7.63 Mbps | **31.60 dB** | **6.86 s（79%）** | 4.75 s / 3.90 s / 2.91 s | 221.7 MiB / 187.0 MiB（**`+0 KiB`**） |
| VA-API 0 跳 H.264→HEVC（`1920×1088`*） | 300/300 | **8.07 s（37.15 FPS）** | 7.64 Mbps | —* | **6.88 s（87%）** | 4.75 s / 3.98 s / 3.04 s | 221.7 MiB / 187.0 MiB（**`+0 KiB`**） |
| VA-API `hwupload` NV12→H.264（`1920×1080`） | 300/300 | **8.01 s（37.48 FPS）** | 7.81 Mbps | **31.50 dB** | **5.81 s（74%）** | 3.78 s / 2.58 s / 1.95 s | 54.9 MiB / 16.0 MiB（**`+0 KiB`**） |
| 对照：软转码 `libx264 ultrafast`（MP4→MP4） | 300/300 | 5.07 s（59.13 FPS） | 8.36 Mbps | 33.72 dB | 26.83 s（550%） | Sentry 2.65 s | — |
| 对照：软转码 `libx264 veryfast`（MP4→MP4） | 300/300 | 11.36 s（26.40 FPS） | 8.08 Mbps | 36.01 dB | 67.68 s（604%） | Sentry 6.98 s | — |

- **卸载倍率与码流完整性**：
  - 无头 H.264 硬编客体 CPU 较 `libx264 ultrafast` / `veryfast` 分别降 **4.7× / 13.0×**（宿客总 CPU 降 **1.7× / 4.8×**，墙钟快 **1.9×** 于 `veryfast`）；HEVC 硬编客体 CPU 较 `libx265 ultrafast` 降 **30.0×**（宿客总 CPU 降 **11.0×**，墙钟快 **3.6×**）；全部 5 个 IDR 帧（第 `0/60/120/180/240` 帧）均前置 `SPS+PPS` / `VPS+SPS+PPS`（`5/5`）。
  - VA-API 0 跳 H.264→H.264 客体 CPU 较 `libx264 ultrafast` / `veryfast` 软转码分别降 **3.9× / 9.9×**（宿客总 CPU 降 **1.6× / 4.1×**，墙钟快 **1.3×** 于 `veryfast`）；`/proc/<ffmpeg>/maps` 零 `/dev/video*` / `memfd` 映射（仅持 `renderD128`/`video32`/`video33` FD），`QC2ImageConverter` 精确以 `1920×1080` 运行且同机 1080p60 并发解编零 `QC2V4l2Codec -ENOMEM`。
- `vainfo` 报告 `ASL Hardware Video Codec (V4L2 M2M)`（`VA-API 1.22`），完整覆盖 `H264`（Constrained Baseline/Main/High）与 `HEVC Main` 的 `VLD`/`EncSlice`/`EncSliceLP` 及 `VP9 Profile 0` `VLD`（不虚报设备缺失的 VP8/AV1/10-bit）。
- *注：VA-API 0 跳 H.264→HEVC 因 libva `VAEncSequenceParameterBufferHEVC` 无裁切字段且 FFmpeg 向 `vaCreateContext` 传入 CTU 对齐 `1920×1088`，输出保留 `1920×1088`；静态 `smptebars` SD `640×360` BT.601 直编取得 `42.60 dB` 原始 YUV PSNR（`Y 47.28 / U 38.63 / V 39.28`）。*

---

## 3. Wayland 桌面零拷贝录屏（Phosh KMS，当前绝对成本）

条件：同第 2 节，Phosh KMS 桌面（`rosetta-release.apk`，`dev.asl.graphics=true`，`/dev/shm` 512 MiB，Tier 1 `AslLayer-0` `DEVICE` 直扫、`AslFallback=0`）；使用 `zwlr_export_dmabuf_manager_v1` 导出合成器 `XR24` dma-buf 直连 VA-API PRIME2 与 V4L2 `DMABUF`（`wl_zc_rec`，各 6–7 s；同机无原生 Linux 对照，标为当前绝对成本）。

| 录屏场景 | 帧数 / 丢帧 | 帧率 / 码率 | 客体 CPU | 宿主 CPU（Sentry / QTI C2 / Gfx / Codec） | `CodecService` `EGL mtrack`（峰→后） | 零拷贝与视觉审计 |
|---|---:|---|---:|---|---|---|
| 竖屏 VA-API H.264（`504×1080`） | 162/162（0 丢） | **26.74 FPS** / 0.20 Mbps | 21% | 54.7% / 13.5% / 17.3% / 13.8% | `8,732 → 0 KiB`（**`+0`**） | 0 `memfd` 映射，`asl-ahb-*-1` + `asl-enc-gl-1` 活跃，`diff_1_3=75.83` |
| 竖屏 VA-API HEVC（`504×1080`） | 186/186（0 丢） | **30.66 FPS** / 1.11 Mbps | 22% | 37.7% / 17.0% / 12.3% / 14.3% | `8,732 → 0 KiB`（**`+0`**） | 0 `memfd` 映射，`smpte170m/tv` VUI，`GraphicsService` `EGL mtrack` `+0 KiB` |
| 竖屏 V4L2 `DMABUF` H.264（`504×1080`） | 566/566（0 丢） | **92.32 FPS** / 0.93 Mbps | 47% | 70.1% / 44.1% / 28.7% / 38.6% | `13,124 → 0 KiB`（**`+0`**） | 仅持 `/dev/video33` + `anon_inode:dmabuf`，`GraphicsService` `EGL mtrack` `+0 KiB` |
| 横屏 VA-API H.264（`1920×864`） | 139/139（0 丢） | **22.88 FPS** / 0.88 Mbps | 20% | 31.5% / 17.7% / 9.6% / 12.1% | `13,169 → 0 KiB`（**`+0`**） | 对比 `screencap`：**`MAE_RGB=8.02`** vs `MAE_RB_swapped=49.34`（无 R↔B 色偏） |
| 录中横竖屏切换 V4L2 H.264（`1920×864`） | 496/496（0 丢） | **68.37 FPS** / 2.11 Mbps | 33% | 65.9% / 46.2% / 27.7% / 33.2% | `26,185 → 0 KiB`（**`+0`**） | `user_rotation 1→0`：`cancels=0`、`geom_changes=1`、`diff_2_3=12.22`，零崩溃 |

全 5 项录屏退出后 `CodecService` `EGL mtrack` 归 `0 KiB`、`GraphicsService` `EGL mtrack` 维持稳态基线（竖屏 `9,836 → 9,836 KiB`、横屏 `10,024 → 9,836 KiB`，零泄漏）；运行期客体 `/proc/<pid>/maps` 零 `memfd:asl-video-enc-in` / dma-buf 映射，实证 `GraphicsService → AhbBroker → CodecService` 跨进程零拷贝闭环。

---

## 4. 无头隔离、配额、空闲自愈与缺装回退

条件：同第 2 节（`rosetta-release.apk` 及对应 Split 组合）。

| 验证维度 | 实测结果 | 关键证据 |
|---|---|---|
| 无头隔离（`graphics=false, codec=true`） | **PASS** | 仅启动 `CodecService`（零 `GraphicsService`）；`/dev/dri*` 与 `LIBVA_*` 缺席；`/dev/video32`（`H264`/`HEVC`/`VP90`）与 `/dev/video33`（`NV12`/`NM12`/`AR24`/`XR24`/`BA24`/`BX24`/`AB24`/`XB24`，`min_number_of_capture_buffers=16`）完整就绪 |
| 单连接 4 实例配额保护 | **PASS** | 第 1–4 路 `STREAMON` 成功，第 5 路立即返回 `EMFILE (24)`；关闭第 1 路后重试第 5 路立即成功 |
| 60 s 空闲回收与自愈 | **PASS** | 空闲满 60 s `CodecService` 自动退出（`Idle singleton codec timed out after 1m`），后续容器访问 `/dev/video33` 透明唤醒新进程并完成 30/30 帧编码 |
| 显式关闭（`graphics=true, codec=false`） | **PASS** | `/dev/dri/{card0,renderD128}` 与 Vulkan 正常；`/dev/video*`、`/mnt/asl/opt/codec`、`LIBVA_*` 缺席，零 `CodecService` |
| 缺装 `split_codec` 分包（仅装 `base`+`graphics`+`devtools`+`audio`） | **PASS** | `dev.asl.graphics=true`（`AUTO`）以 `rc=0` 正常启动，`/dev/dri/*` + Vulkan 可用，Sentry 仅记软告警 `boot: 探测硬编解码器 ... 失败: I/O error`，零崩溃；显式 `dev.asl.codec=true` 以 `rc=125` 精确报错 `Optional feature 'codec' is not installed (requested by dev.asl.codec)` |

---

## 成本归因与覆盖缺口

- **硬编卸载与色彩对齐**：独立 GL 线程与 Qualcomm Venus 硬编将 1080p60 客体 CPU 压低 **13.0×–30.0×**，VA-API 0 跳转码留在同进程 `LocalFrameStore` 且 `priority=1` 避开实时配额抢占；`EglBlitter` 按源矩阵解码并同步在输出侧配置 `smpte170m` VUI 与 `0x10c40000` dataspace，消除 Qualcomm `QC2C2DEngine` BT.601 Limited 转换导致的色偏。

| 未覆盖项 | 当前边界 |
|---|---|
| `CameraService` 真机采集闭环 | `/dev/video0..N` 零开镜列举、CPU `MMAP`（旋转/镜像）、`HW_AHB` 零拷贝预览与 `v4l2src io-mode=dmabuf ! v4l2h264enc` 录制及停流 0 ms 熄灯的真机数据尚待补采 |
