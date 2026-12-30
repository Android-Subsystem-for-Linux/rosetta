# 硬件视频编解码与摄像头零拷贝实测

[文档目录](../README.md) · [硬件编解码架构](../subsystems/media/codec.md) · [摄像头架构](../subsystems/media/camera.md) · [GPU 基准](gpu.md) · [桌面与长稳实测](desktop.md) · [音频实测](audio.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / Qualcomm Venus，Android 14）与 Honor 20 Pro（`YAL-AL10`，Kirin 980 / Mali-G76，Android 10）上，独立单例 `CodecService` 与 `CameraService` 全面跑通了 1080p60 硬件解码、无头硬编、VA-API 零拷贝转码、桌面零拷贝录屏与摄像头零拷贝预览/录制闭环。** 核心数据一览：

- **硬件解码与编码**：1080p60 硬件解码达 **171 FPS**（与软解逐比特一致，`PSNR=inf`）；无头 `/dev/video33` 硬编达 **52.15 / 47.92 FPS**，客体 CPU 比软编低 **13.0× / 30.0×**；VA-API 同进程 0 跳转码达 **34.14 / 37.15 FPS**。
- **桌面录屏与隔离**：Phosh KMS 零拷贝录屏达 **92.32 FPS**（V4L2）与 **30.66 FPS**（VA-API），全路径退出后 `EGL mtrack` 显存零泄漏（`+0 KiB`）；未安装 `split_codec` 分包时，开启 `dev.asl.graphics=true` 也能静默正常启动。
- **摄像头采集与零拷贝录制**：Honor 20 Pro 跑通 `/dev/video0..5` 零开镜枚举、未授权 `-EACCES` 门禁、CPU `MMAP` 三格式（**26.9–29.9 FPS**）、`HW_AHB` 零拷贝预览（**29.7–29.8 FPS**）以及 `v4l2src io-mode=dmabuf ! v4l2h264enc output-io-mode=dmabuf-import` 前后摄 90/90 帧硬编录制（**27.7 / 30.3 FPS**，`EGL mtrack` `+0 KiB`），停流 20–27 ms 关镜、空闲 60 s 自动退出并透明自愈。

---

## 1. 硬件视频解码（`/dev/video32` V4L2 M2M / VA-API）

**本节检验 1080p60 H.264 / HEVC / VP9 硬件解码的画面精度、CPU 卸载效果和反复开关稳定性。** 结论：8 路解码精度全部与 FFmpeg 软解逐比特一致（`PSNR=inf`），HEVC / H.264 解码 CPU 分别降低约 2.5× 与 1.7–2.2×，纯解码吞吐达 171 FPS，130 轮连续开关零 FD 泄漏。

条件：Redmi 22101317C（API 34，Qualcomm Venus `c2.qti.{avc,hevc,vp9}.decoder`），提交 `867d03a8`（V4L2 M2M / VA-API 解码通路未变动），`rosetta-debug.apk`，ARM64 8 核，1080p60 码流（H.264 / HEVC / VP9）。

| 测试项 | 结果 | 实测指标 |
|---|---|---|
| V4L2 M2M & VA-API 1080p60 精度（8 路 × 60 帧） | **8 / 8 PASS** | 全部 **`PSNR=inf`**（与 FFmpeg 软解逐比特一致） |
| 300 帧 HEVC / H.264 High CPU 卸载（`ffmpeg -f null -`） | **~2.5× / ~1.7–2.2× 降低** | HEVC 软解 CPU 18.02 s vs VA-API **7.10 s**；H.264 软解 11.53 s vs VA-API **6.83 s** |
| V4L2 M2M 零拷贝纯解码吞吐（59 帧 1080p H.264） | **171 FPS** | 耗时 0.345 s |
| 130× 连续 open/decode/close 压测 | **PASS** | 100 轮耗时 16.22 s，FD 收敛无泄漏 |

---

## 2. 无头硬编（`/dev/video33`）与 VA-API 0 跳转码（Release APK）

**本节在 1080p60 编码和转码场景下，把无头 V4L2 硬编、VA-API 0 跳转码与同机 FFmpeg 软编做了对照。** 结论：硬编把客体 CPU 压低了 4.7×–30.0×（HEVC 硬编墙钟比 `libx265 ultrafast` 快 3.6×），且全部路径退出后 `EGL mtrack` 显存零泄漏；已知局限是 VA-API 0 跳 H.264→HEVC 因 libva 接口缺少裁切字段，输出分辨率会保留 CTU 对齐的 `1920×1088`。

- **设备与产物**：Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Qualcomm Venus `c2.qti.{avc,hevc}.encoder` + `c2.qti.{avc,hevc,vp9}.decoder`，Android 14 / API 34），`rosetta-release.apk`（`debuggable=false`，`cmd package compile -m speed -f`，ARM64 8 核），基于提交 `88b0d0f7` 并合入 `CodecService` 色彩 dataspace、`priority=1`、`encMinCaptureBufs=16`、`RGBA32`/`RGBX32` 与 0 跳裁切修复。
- **输入与口径**：1080p60 300 帧（5 s、`testsrc2`、`8 Mbps`、`GOP=60`），使用默认 FFmpeg 命令（不额外覆盖 `-num_capture_buffers`），对照同机同容器 FFmpeg 软编（`libx264` / `libx265`）。硬件 Surface 编码器按 BT.601 Limited 转换并如实写入 `smpte170m/tv` VUI；RGB PSNR 测算时，源按源色域、编码输出按内嵌 `smpte170m` VUI 同转 `rgb24` 后对比。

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

- **无头硬编卸载幅度与码流完整性**：H.264 硬编的客体 CPU 比 `libx264 ultrafast` / `veryfast` 分别低 **4.7× / 13.0×**（宿客总 CPU 低 **1.7× / 4.8×**，墙钟比 `veryfast` 快 **1.9×**）；HEVC 硬编的客体 CPU 比 `libx265 ultrafast` 低 **30.0×**（宿客总 CPU 低 **11.0×**，墙钟快 **3.6×**）。全部 5 个 IDR 帧（第 `0/60/120/180/240` 帧）都正确前置了 `SPS+PPS` 或 `VPS+SPS+PPS`（`5/5`）。
- **VA-API 0 跳转码实证**：H.264→H.264 的客体 CPU 比 `libx264 ultrafast` / `veryfast` 软转码分别低 **3.9× / 9.9×**（宿客总 CPU 低 **1.6× / 4.1×**，墙钟比 `veryfast` 快 **1.3×**）。检查 `/proc/<ffmpeg>/maps` 确认没有任何 `/dev/video*` 或 `memfd` 映射（只持有 `renderD128`、`video32`、`video33` FD）；`QC2ImageConverter` 精确按 `1920×1080` 运行，1080p60 并发解编未触发 `QC2V4l2Codec -ENOMEM`。
- **能力声明准确**：`vainfo` 报告 `ASL Hardware Video Codec (V4L2 M2M)`（`VA-API 1.22`），完整覆盖 `H264`（Constrained Baseline / Main / High）与 `HEVC Main` 的 `VLD`/`EncSlice`/`EncSliceLP` 以及 `VP9 Profile 0` `VLD`，不会虚报设备本身缺失的 VP8、AV1 或 10-bit。
- *注：VA-API 0 跳 H.264→HEVC 由于 libva 的 `VAEncSequenceParameterBufferHEVC` 没有裁切字段，而 FFmpeg 向 `vaCreateContext` 传入了 CTU 对齐的 `1920×1088`，因此输出保持 `1920×1088`；另外静态 `smptebars` SD `640×360` BT.601 直编的原始 YUV PSNR 为 `42.60 dB`（`Y 47.28 / U 38.63 / V 39.28`）。*

---

## 3. Wayland 桌面零拷贝录屏（Phosh KMS，当前绝对成本）

**本节在 Phosh KMS 桌面上直接导出合成器 dma-buf 画面送进硬编码器录屏，检验跨进程零拷贝、横竖屏旋转与色彩准确度。** 结论：V4L2 录屏达 92.32 FPS、VA-API 达 30.66 FPS，5 项场景全部 0 丢帧、无红蓝通道反色，录屏中途横竖屏旋转不崩溃，退出后双方进程显存均零泄漏。

条件：同第 2 节，Phosh KMS 桌面（`rosetta-release.apk`，`dev.asl.graphics=true`，`/dev/shm` 512 MiB，Tier 1 `AslLayer-0` `DEVICE` 直扫、`AslFallback=0`）。使用 `zwlr_export_dmabuf_manager_v1` 导出合成器 `XR24` dma-buf 直连 VA-API PRIME2 和 V4L2 `DMABUF`（`wl_zc_rec`，各录 6–7 s；同机无原生 Linux 对照，标为当前绝对成本）。

| 录屏场景 | 帧数 / 丢帧 | 帧率 / 码率 | 客体 CPU | 宿主 CPU（Sentry / QTI C2 / Gfx / Codec） | `CodecService` `EGL mtrack`（峰→后） | 零拷贝与视觉审计 |
|---|---:|---|---:|---|---|---|
| 竖屏 VA-API H.264（`504×1080`） | 162/162（0 丢） | **26.74 FPS** / 0.20 Mbps | 21% | 54.7% / 13.5% / 17.3% / 13.8% | `8,732 → 0 KiB`（**`+0`**） | 0 `memfd` 映射，`asl-ahb-*-1` + `asl-enc-gl-1` 活跃，`diff_1_3=75.83` |
| 竖屏 VA-API HEVC（`504×1080`） | 186/186（0 丢） | **30.66 FPS** / 1.11 Mbps | 22% | 37.7% / 17.0% / 12.3% / 14.3% | `8,732 → 0 KiB`（**`+0`**） | 0 `memfd` 映射，`smpte170m/tv` VUI，`GraphicsService` `EGL mtrack` `+0 KiB` |
| 竖屏 V4L2 `DMABUF` H.264（`504×1080`） | 566/566（0 丢） | **92.32 FPS** / 0.93 Mbps | 47% | 70.1% / 44.1% / 28.7% / 38.6% | `13,124 → 0 KiB`（**`+0`**） | 仅持 `/dev/video33` + `anon_inode:dmabuf`，`GraphicsService` `EGL mtrack` `+0 KiB` |
| 横屏 VA-API H.264（`1920×864`） | 139/139（0 丢） | **22.88 FPS** / 0.88 Mbps | 20% | 31.5% / 17.7% / 9.6% / 12.1% | `13,169 → 0 KiB`（**`+0`**） | 对比 `screencap`：**`MAE_RGB=8.02`** vs `MAE_RB_swapped=49.34`（无 R↔B 色偏） |
| 录中横竖屏切换 V4L2 H.264（`1920×864`） | 496/496（0 丢） | **68.37 FPS** / 2.11 Mbps | 33% | 65.9% / 46.2% / 27.7% / 33.2% | `26,185 → 0 KiB`（**`+0`**） | `user_rotation 1→0`：`cancels=0`、`geom_changes=1`、`diff_2_3=12.22`，零崩溃 |

5 项录屏全部结束后，`CodecService` 的 `EGL mtrack` 归回 `0 KiB`，`GraphicsService` 的 `EGL mtrack` 维持稳态基线（竖屏 `9,836 → 9,836 KiB`、横屏 `10,024 → 9,836 KiB`，零泄漏）。运行期间客体 `/proc/<pid>/maps` 中没有任何 `memfd:asl-video-enc-in` 或 dma-buf 映射，证实了 `GraphicsService → AhbBroker → CodecService` 的跨进程零拷贝闭环。

---

## 4. 无头隔离、配额、空闲自愈与缺装回退

**本节验证 `CodecService` 脱离图形服务独立运行、并发配额限流、空闲回收重启以及缺装可选分包时的降级行为。** 全部 5 项均通过。

条件：同第 2 节（`rosetta-release.apk` 及对应 Split 组合）。

| 验证维度 | 实测结果 | 关键证据 |
|---|---|---|
| 无头隔离（`graphics=false, codec=true`） | **PASS** | 只启动 `CodecService`，不拉起 `GraphicsService`；容器内没有 `/dev/dri*` 和 `LIBVA_*`，但 `/dev/video32`（`H264`/`HEVC`/`VP90`）与 `/dev/video33`（`NV12`/`NM12`/`AR24`/`XR24`/`BA24`/`BX24`/`AB24`/`XB24`，`min_number_of_capture_buffers=16`）完整可用 |
| 单连接 4 实例配额保护 | **PASS** | 第 1–4 路 `STREAMON` 成功，第 5 路立即返回 `EMFILE (24)`；关闭第 1 路后再试第 5 路立刻成功 |
| 60 s 空闲回收与自愈 | **PASS** | 空闲满 60 s 后 `CodecService` 自动退出（`Idle singleton codec timed out after 1m`）；后续容器访问 `/dev/video33` 时透明唤醒新进程，并顺利完成 30/30 帧编码 |
| 显式关闭（`graphics=true, codec=false`） | **PASS** | `/dev/dri/{card0,renderD128}` 与 Vulkan 正常可用；`/dev/video*`、`/mnt/asl/opt/codec` 与 `LIBVA_*` 均不存在，零 `CodecService` 进程 |
| 缺装 `split_codec` 分包（仅装 `base`+`graphics`+`devtools`+`audio`） | **PASS** | 开 `dev.asl.graphics=true`（`AUTO`）时以 `rc=0` 正常启动，`/dev/dri/*` 和 Vulkan 可用，Sentry 只记一条软告警 `boot: 探测硬编解码器 ... 失败: I/O error`，零崩溃；显式要求 `dev.asl.codec=true` 时则以 `rc=125` 精确报错 `Optional feature 'codec' is not installed (requested by dev.asl.codec)` |

---

## 5. 摄像头真机采集与零拷贝编码闭环（`CameraService`）

**本节在具备多颗后摄与前摄的真机上实测 `CameraService`（`/dev/video0..N`）的零开镜枚举、权限门禁、CPU `MMAP` 三格式旋转/镜像、`HW_AHB` 零拷贝预览与直连 `/dev/video33` 硬编录制，以及停流关镜与 60 s 空闲自愈。** 结论：全部 9 个维度一次跑通，GStreamer `v4l2src io-mode=dmabuf ! v4l2h264enc output-io-mode=dmabuf-import` 全程 0 `memfd` 映射、零告警、退出后 `EGL mtrack` 归零（`+0 KiB`）；API 29 真机不含 Android 12+ 系统绿点，该视觉项与 `camera` FGS 租约尚待在 API 31+ 真机上补验。

- **设备与产物**：Honor 20 Pro（`YAL-AL10`，Kirin 980 / Mali-G76，6 颗物理摄像头含主后摄与前摄，Android 10 / API 29），`rosetta-release.apk`（SHA-256 `6bb2245f…968e`，`cmd package compile -m speed -f`，ARM64 8 核前台；为保留容器镜像 `asl-cam-test:bookworm` 采用 `adb install -r` 覆盖安装并重置 `CAMERA` 权限，不作为升级兼容结论），基于提交 `a926e512` 并合入多摄主后/主前固定排序与标准分辨率保留、`/dev/video0..N` `ENUMINPUT`/`G_INPUT`/`S_INPUT`/`CROPCAP`/`G_SELECTION`、客体 `CLOCK_MONOTONIC` 时间戳锚定与 `/dev/video33` 单平面 `NV12` 统一修复。

| 验证维度 | 实测结果 | 关键数据与证据 |
|---|---|---|
| 零开镜枚举与排序（未授 `CAMERA` 权限） | **PASS** | `v4l2-ctl --list-devices` 严格映射 `/dev/video0`（`ASL Back Camera 1`）、`/dev/video1`（`ASL Front Camera`）、`/dev/video2..5`（辅助后摄）；`1280×720`/`1920×1080`/`640×480`/`320×240` 与 `ENUMINPUT`/`G_INPUT`/`CROPCAP` 完整应答；`dumpsys media.camera` 全部 6 颗镜头保持 `closed` |
| 运行期 `CAMERA` 权限门禁 | **PASS** | 未授 `CAMERA` 权限调用 `VIDIOC_STREAMON` 立即返回 `EACCES (13)`，不打开任何硬件相机 |
| CPU `MMAP` 后摄 `/dev/video0`（`1280×720` × 60 帧） | **PASS** | `NV12` **27.41 FPS**（`STREAMOFF` 25.0 ms）、`YU12` **26.90 FPS**（18.1 ms）、`YUYV` **27.20 FPS**（13.2 ms），帧时间戳严格单调（`non_mono=0`） |
| CPU `MMAP` 前摄 `/dev/video1`（三格式 + VGA） | **PASS** | `1280×720`：`NV12` **29.69 FPS**、`YU12` **29.37 FPS**、`YUYV` **29.89 FPS**；`640×480 NV12` **29.73 FPS**（30/30 帧，460,800 B）；实拍样张核验竖屏旋正与前摄水平镜像均正确 |
| `ffmpeg -f v4l2` 直连抓拍与横竖屏旋转 | **PASS** | `ffmpeg -f v4l2 -input_format nv12 -video_size 1280x720 -i /dev/video{0,1} -frames:v 1` 直接出图；`user_rotation 0→1→0` 下前摄 `30.63 FPS`，实拍样张按 90° 顺时针旋正并保持前摄镜像 |
| 同镜头多客户端扇出与跨镜头抢占 | **PASS** | 双进程并发读 `/dev/video0`（`NV12` **27.05 FPS** + `YU12` **26.55 FPS**）共享单一 CameraX 用例；`/dev/video0` 流活跃时启动 `/dev/video1`，旧流明确收到 `EBUSY (16)`，新流以 **29.43 FPS** 正常接管 |
| `HW_AHB` 零拷贝预览与 `mmap()` 拒绝 | **PASS** | 预 `EXPBUF` 后 `STREAMON` 命中 `HW_AHB`，活动期 `v4l2 mmap()` 与 `dmabuf mmap()` 均返回 `EINVAL`；`DRM_IOCTL_PRIME_FD_TO_HANDLE` 60/60 帧（后摄 **29.83 FPS**、前摄 **29.71 FPS**）；`EGL_LINUX_DMA_BUF_EXT` + `GL_TEXTURE_EXTERNAL_OES`（`GraphicsService`）30/30 帧读回画面与 CPU 样张朝向/镜像/色彩完全一致 |
| GStreamer 零拷贝录制（`v4l2src io-mode=dmabuf ! v4l2h264enc output-io-mode=dmabuf-import`） | **PASS** | `1280×720` × 90 帧：后摄 `/dev/video0` **90/90 帧**（**27.69 FPS**，2.13 Mbps，864.8 KB），前摄 `/dev/video1` **90/90 帧**（**30.28 FPS**，3.71 Mbps，1.38 MB）；全程零 `CROPCAP`/时钟脱钩告警；录中审计 `/proc/<gst>/maps` 仅持 `/dev/video*` 与 `anon_inode:dmabuf`（**0** `memfd` 映射），宿主 `asl-cam-gl-1` + `asl-ahb-*` + `asl-enc-gl-4` 活跃；解码抽帧与 CPU/EGL 样张一致；退出后 `CameraService` 与 `CodecService` `EGL mtrack` 均归 `0 KiB`（**`+0 KiB`**）；同步复验 `ffmpeg h264_v4l2m2m` 60/60 帧零回退 |
| 停流即刻关镜、60 s 空闲回收与自愈 | **PASS** | `STREAMOFF` 立即触发主线程 `unbindAll()`，Camera2 HAL 在 **20.2–26.5 ms** 内关闭（`CXCP#CameraDevice-{0,1}#close`），`dumpsys media.camera` 归零；空闲满 60 s 后进程自动退出（`Idle singleton camera timed out after 1m`）；同容器内下次 `open("/dev/video0")` + `STREAMON` 在 **356.4 ms** 内透明唤醒新进程并完成 15/15 帧采集（**27.02 FPS**） |

---

## 成本归因与覆盖缺口

- **硬编卸载与同进程转码**：独立 GL 线程配合 Qualcomm Venus 硬编，把 1080p60 客体 CPU 压低了 **13.0×–30.0×**。VA-API 0 跳转码把解码帧直接留在同进程的 `LocalFrameStore` 里，同时设 `priority=1` 避开实时配额抢占，消除跨进程拷贝。
- **消除高通色彩偏移**：`EglBlitter` 先按输入源矩阵正确解码，再在输出端同步配置 `smpte170m` VUI 和 `0x10c40000` dataspace，彻底解决 Qualcomm `QC2C2DEngine` 按 BT.601 Limited 转换造成的色偏。
- **摄像头零拷贝直连编码**：`/dev/video33` 收口为单平面 `NV12` 与 6 种 32bpp 格式后，GStreamer `v4l2h264enc output-io-mode=dmabuf-import` 直接导入 `/dev/video0..N` 导出的单 FD `cameraDmaBufFD`，全程经 `CameraService`（`asl-cam-gl-*`）→ `AhbBroker` → `CodecService`（`asl-enc-gl-*`）零拷贝闭环，客体进程零 `memfd` 映射。

| 未覆盖项 | 当前边界 |
|---|---|
| Android 12+ `camera` FGS 与系统隐私绿点真机复验 | Honor 20 Pro（API 29）已验证 `STREAMOFF` 20–27 ms 立即关镜、60 s 空闲回收与自愈，`camera` FGS 租约与撤销状态机由单测 `CameraSessionHostTest` 覆盖；Android 12+（API 31+）系统状态栏摄像头绿点 0 ms 熄灭与 `camera` FGS 租约尚待在 API 31+ 真机上补验 |
