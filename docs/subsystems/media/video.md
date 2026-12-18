# 硬件视频解码（V4L2 M2M / VA-API）

[文档目录](../../README.md) · [图形与媒体架构](architecture.md) · [Wayland 与桌面](wayland.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

**容器开启 `--label dev.asl.display=true` 且宿主设备存在硬件视频解码器时，ASL 通过 V4L2 M2M 状态解码节点 `/dev/video0` 与 VA-API 驱动 `asl_drv_video.so` 提供端到端零拷贝硬件视频解码：客体压缩码流经 UniFFI `&mut [u8]` 零拷贝填入 Android `MediaCodec` 原生 `DirectByteBuffer`，硬件解码出的 `NV12`/`P010` 帧直接落入 NDK `AImageReader` 的 `AHardwareBuffer`，客体播放器经 `zwp_linux_dmabuf_v1` 交由客体合成器再经 KMS `ADDFB2` 提交给 Tier 1 `ASurfaceControl` HWC `DEVICE` Overlay 直接扫描输出。** 整体架构见 [图形与媒体架构](architecture.md)，真机 PSNR 与 CPU 卸载实测见 [图形与桌面渲染实测](../../results/graphics-and-desktop.md)。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器"]
        Player["ffmpeg · mpv · GStreamer · Chromium"]
        VA["asl_drv_video.so<br/>VA-API 驱动（H.264 / HEVC / VP8 / VP9 / AV1）"]
        DevNode["/dev/video0（字符设备 81:0）"]
        Player -->|"VA-API"| VA
        VA -->|"V4L2 M2M ioctl"| DevNode
        Player -->|"直连 V4L2 M2M"| DevNode
    end
    subgraph Sentry["2. gVisor Sentry（extensions/v4l2）"]
        V4L2Dev["V4L2 M2M 状态解码器<br/>OUTPUT（密封 memfd 码流）+ CAPTURE（DMA-BUF / 密封 memfd）"]
    end
    DevNode --> V4L2Dev
    subgraph Host["3. Android DisplayTrade（runtime/display）"]
        VS["VideoServer（&lt;dir&gt;/video SEQPACKET）<br/>Tokio AsyncFd · 单帧在途节流"]
        MC["VideoDecoderHost.kt<br/>异步硬件 MediaCodec（优先级/帧率/VP8-VP9 低延迟调优）"]
        AIR["NDK AImageReader<br/>COMPOSER_OVERLAY AHB"]
        Store["VideoFrameStore<br/>NV12/P010 AHB 与 SYNC_IOC_MERGE 释放围栏"]
        KMS["KMS / ASurfaceControl<br/>HWC DEVICE Overlay 直出"]
        GLES["gfxstream NativeGlBlitter<br/>池化 RGBA8 AHB + 异步原生围栏"]
        VS <-->|"UniFFI suspend + &amp;mut [u8] 零拷贝"| MC
        MC --> AIR --> Store
        Store -->|"KMS Overlay"| KMS
        KMS -->|"previousReleaseFenceFd"| Store
        Store -->|"ExternalAhbResolver"| GLES
        GLES -->|"ExternalAhbReleaseFenceCallback"| Store
    end
    V4L2Dev <-->|"SEQPACKET + 可选 acquire_fence FD"| VS
    Store -->|"导出 CAPTURE DMA-BUF"| V4L2Dev
```

## 支持范围与硬件探测规则

`VideoDecoderHost.discoverHardwareCodecs()`（`runtime/display/android/src/main/kotlin/com/github/asl/sys/display/VideoDecoderHost.kt`）在 `DisplayTrade` 启动时遍历 `MediaCodecList(REGULAR_CODECS)`，**仅接受真实硬件解码器**（拒绝 `omx.google.`、`c2.android.` 前缀及包含 `.sw.`、`ffmpeg` 的软件编解码器，并强制要求 `info.isHardwareAccelerated == true && !info.isSoftwareOnly`），不做软件解码回退：

| 编解码器 | V4L2 FourCC | VA-API Profile | 输出像素格式 | 说明 |
| --- | --- | --- | --- | --- |
| H.264 / AVC | `H264` | Constrained Baseline / Main / High | `NV12`（8-bit） | 含 B 帧重排与 Annex B 打包 |
| H.265 / HEVC | `HEVC` | Main / Main10 | `NV12`、`P010`（10-bit） | 10-bit 需硬件解码器支持 Main10 |
| VP8 | `VP80` | Version 0–3 | `NV12`（8-bit） | `asl_drv_video.so` 直送帧缓冲 |
| VP9 | `VP90` | Profile 0 / Profile 2 | `NV12`、`P010`（10-bit） | `asl_drv_video.so` 直送帧缓冲 |
| AV1 | `AV01` | Profile 0（Main） | `NV12`、`P010` | 仅当设备存在硬件 AV1 解码器时暴露 |

只有当至少探测到一个硬件解码器且 `VideoServer` 成功监听 `<dir>/video` 时，宿主才在 Kumquat `QUERY_HOST_CAPS` 中置位 `HOST_CAP_VIDEO_DECODE`：

- Sentry 仅在容器声明 `--label dev.asl.display=true` 且宿主具备 `HOST_CAP_VIDEO_DECODE` 时创建 `/dev/video0`（字符设备 `81:0`）并注入 `LIBVA_DRIVER_NAME=asl` 与 `LIBVA_DRIVERS_PATH=/mnt/asl/opt/graphics/lib/dri`；
- 非显示容器或无硬件解码器的设备均不暴露 `/dev/video0` 与 VA-API 环境变量。

## 关键零拷贝与稳定性机制

### 1. 零拷贝码流输入与 `MediaCodec` 调优

- 客体 `OUTPUT` 队列缓冲区使用宿主共享密封 `memfd`，`QBUF` 时仅通过 `SOCK_SEQPACKET` 发送偏移、长度与时间戳，不拷贝码流字节；
- Kotlin 侧在 `MediaCodec.Callback.onInputBufferAvailable` 拿到 `MediaCodec.getInputBuffer(index)` 的原生 `DirectByteBuffer` 后，通过 UniFFI `0.33.0` `&mut [u8]` 零拷贝绑定直接由 Rust 从共享 `memfd` 写入目标 `ByteBuffer`，跳过 JVM 堆拷贝；
- `VideoDecoderHost.kt` 在配置硬件 `MediaCodec` 时设置 `KEY_PRIORITY = 0` 与按 `VideoCapabilities` 夹紧至 `[30, 60]` 的保守 `KEY_OPERATING_RATE`（兼容 V4L2 默认 1080p 打开后动态重配至 4K 及多实例配额），并在 Android API 30+ 仅对无 B 帧重排的 `VP8`/`VP9` 且硬件声明 `FEATURE_LowLatency` 时开启 `KEY_LOW_LATENCY = 1`（绝不对 H.264/HEVC 无条件开启以保持 B 帧重排精度）；若特定硬件驱动拒绝调优参数，先 `release()` 释放失败实例再以基础 `MediaFormat` 重建配置。

### 2. 单帧在途输出、零令牌事件与零丢帧（`AImageReader` + `BufferQueue`）

Android `BufferQueue` 在消费者尚未 `acquireNextImage` 时，如果 `MediaCodec.releaseOutputBuffer(index, true)` 连续投递第二帧，队列会静默覆盖（丢弃）未取出的旧帧，导致高帧率或含 B 帧重排的码流出现丢帧与超时。`DecoderInstance`（`runtime/display/native/src/video/instance.rs`）强制执行两项不变量：

- **至多 1 帧未取出在途**：`dispatch_ready_outputs()` 仅在 `awaiting_images.is_empty()` 且池内有空闲 `AImage` 槽位（上限 32 帧，兼容 16 帧 H.264 High DPB）时释放下一个 `MediaCodec` 输出缓冲；一旦 `AImageReader_acquireNextImageAsync` 取出第 `N` 帧，立即派发第 `N+1` 帧渲染，实现流水线并行且零静默丢帧；
- **精简事件与 EOS 严格保序**：`VIDEO_EVT_OUTPUT_READY` 仅经 `SCM_RIGHTS` 附带可选的 `acquire_fence` FD（有围栏时 1 个 FD，无围栏时 0 个 FD，不创建额外令牌 `memfd`）；通过 `sending_outputs` 计数器保证所有已取出帧的 `VIDEO_EVT_OUTPUT_READY` 全部发送完毕后才发出 `VIDEO_EVT_EOS`，消除末帧与 `EOS` 竞态。

### 3. 硬件扫描 / GLES 池化异步导入与 `VideoFrameStore` 围栏回收

- 每个解码出的 `AImage` 由 `VideoFrameStore`（句柄区间 `0xC000_0000..`）持有其 `AHardwareBuffer`、解码完成 `acquire_fence` 以及按 `MediaFormat`（`COLOR_STANDARD`/`COLOR_TRANSFER`/`COLOR_RANGE`）映射的 Android `ADataSpace`；
- **KMS / HWC Overlay 直出路径**：客体播放器通过 `VIDIOC_EXPBUF` 或 `vaExportSurfaceHandle(VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2)` 导出 `dma-buf` FD 经 `zwp_linux_dmabuf_v1` 交给客体合成器，合成器再经 `/dev/dri/card0` `DRM_IOCTL_MODE_ADDFB2` 提交给宿主 `KmsServer`；宿主直接查表定位 `VideoFrameStore` 句柄交由 `ASurfaceControl` 零拷贝扫描输出，HWC 替换该帧时通过 `previousReleaseFenceFd` 回传释放围栏；
- **GLES 合成路径（池化 RGBA8 AHB + 全异步原生围栏）**：当客体 GLES 合成器或播放器（如 `wlroots`、`mpv --vo=gpu`）经 `EGLImage` 采样外部 YUV 视频句柄时，`gfxstream` 通过 `ColorBufferGl::createFromExternalAhb` 跳过占位纹理与阻塞 `glFinish()`，在 `NativeGlBlitter` 6 槽 RGBA8 `AHardwareBuffer`/FBO/`EGLImage` 复用池上以 `EGL_ANDROID_native_fence_sync` + `glFlush()` 异步完成 YUV→RGBA8 blit，将 `blitDoneFd` 导入消费者 `EGLImage`（`eglImportImageFenceFDANDROID`）并经 `ExternalAhbReleaseFenceCallback` 异步回传 `VideoFrameStore`；客体 `EmulatedEglContext` 在每次 `flush`/`swap`/上下文切换时为所有在用视频槽位盖上最新读完围栏，保证 24/30 fps → 60/120 Hz 重复刷新零撕裂；
- **两阶段释放与 `SYNC_IOC_MERGE` 合并**：`OwnedVideoImage::record_release_fence` 对多方释放围栏（HWC `previousReleaseFenceFd` 与 GLES `blitDoneFd`）执行 `poll(0)` 短路 + `SYNC_IOC_MERGE` 合并；当已导入 GL 的视频帧引用归零时，`VideoFrameStore::release` 先将条目置 `refs = 0`（保持条目可见以便仍在途的 `ExternalAhbReleaseFenceCallback` 写入围栏）并调用 `close_color_buffer`，待 `gfxstream` 在 `FrameBuffer::m_lock` 上完成串行化清理后再移除条目并经 `AImage_deleteAsync` 归还合并后的释放围栏。

### 4. 密封 `memfd` 零中转 CPU NV12 回读

- Sentry `hostdev.CreateMemfdBacking`（`runtime/core/sentry/pkg/sentry/extensions/internal/hostdev/backing.go`）统一以 `MFD_ALLOW_SEALING` + `F_SEAL_SHRINK|F_SEAL_GROW|F_SEAL_SEAL` 密封定长捕获与读回 `memfd`，`v4l2` 尺寸计算对奇数宽高 NV12 色度平面使用上取整对齐；
- 当客体经 `V4L2_MEMORY_MMAP` 或 `vaGetImage`（`VIDEO_CMD_READ_FRAME`）请求 CPU NV12 回读时，宿主 `video/nv12_fd.rs` 校验目标 FD 的 `F_SEAL_SHRINK` 密封与 `fstat` 大小，通过 `MAP_SHARED` 映射并直接以原始指针调用 `asl_libyuv::android420_to_nv12_ptr` 写出紧凑 NV12，消除整帧堆中转缓冲与 `pwrite` 二次拷贝，同时在内核层杜绝截断 `SIGBUS`。

### 5. VA-API 驱动（`guest/graphics/vaapi/`，`asl_drv_video.so`）

`asl_drv_video.so` 是纯 Rust 轻量 VA-API 驱动（`-Cpanic=abort` `cdylib`），将 `vaRenderPicture` 的 slice-level 参数按编解码器重建为完整访问单元后送入 `/dev/video0` V4L2 M2M 状态解码器：

- **H.264 / HEVC 参数集与重排控制**：分别锁存最近一次 `VPS`/`SPS`/`PPS` 与按片类型区分的参考列表，避免 GOP 中间重复发送 SPS 触发高通 Venus 解码器重置；对 H.264 High 码流按 ITU-T Annex E 在 SPS VUI 中注入 `bitstream_restriction_flag`（`max_num_reorder_frames`），消除播放器不必要的 16 帧首帧排队延迟；
- **上下文独立解码器锁粒度**：每个 `Context` 持有独立的 `Arc<V4l2DecoderHandle>`（`guest/graphics/vaapi/src/driver.rs`），`vaSyncSurface`/读回等阻塞轮询先释放全局驱动锁再锁定对应解码器，同时 capture `QBUF`/`EXPBUF` 直接通过共享 FD 执行、不阻塞于解码器内部锁，消除锁序反转与提交期卡顿，并在上下文销毁时清理残留表面状态与固定捕获槽；
- **播放器探测面支持**：`mpv --vo=dmabuf-wayland` 在解码首帧前会对刚创建的空闲 `VASurfaceID` 调用 `vaExportSurfaceHandle(DRM_PRIME_2)` 探测通路；驱动对空闲探测面返回占位密封 `memfd`，已解码面返回真实 `VideoFrameStore` DMA-BUF FD。

## 容器内使用示例

```sh
# 查询硬件 VA-API 能力与支持 Profile
vainfo

# 查询 V4L2 M2M 设备与格式
v4l2-ctl -d /dev/video0 --all

# FFmpeg 硬件解码（V4L2 M2M 或 VA-API）
ffmpeg -c:v h264_v4l2m2m -i input.mp4 -f null -
ffmpeg -hwaccel vaapi -vaapi_device /dev/dri/renderD128 -i input.mp4 -f null -

# mpv 零拷贝硬件解码 + Wayland DMA-BUF 直接叠加播放
mpv --hwdec=vaapi --vo=dmabuf-wayland input.mp4
```
