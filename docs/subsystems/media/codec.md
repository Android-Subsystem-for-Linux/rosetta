# 硬件视频编解码（V4L2 M2M / VA-API）

[文档目录](../../README.md) · [显示与图形架构](../display/architecture.md) · [摄像头子系统](camera.md) · [原生桌面与输入法接入](../display/desktop.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/codec/` · `guest/codec/vaapi/` · `framework/media/` · `bindings/libyuv/` · `contracts/dbus/` · `runtime/core/go/sentry/pkg/sentry/extensions/v4l2/`

**硬件视频解码与编码独立运行在归属可选 `split_codec` Split APK 的按需空闲退出单例 `CodecTrade`（`runtime/codec/`，`SharedSingleton(idleTimeout = 60s)`，经 `CodecDriver` `@AutoService(ContainerDriver::class)` 接入 `SentryTrade`）中，与 `DisplayTrade` 彻底解耦。容器开启 `--label dev.asl.codec=true`（或开启 `dev.asl.display=true` 且未显式禁用 `dev.asl.codec=false`）且宿主存在硬件编解码器时，Sentry 暴露 `/dev/video32`（V4L2 M2M 硬件解码）与 `/dev/video33`（V4L2 M2M 硬件编码），并在配合图形容器时加载位于 `split_codec` 的独立客体 VA-API 驱动 `/mnt/asl/opt/codec/lib/dri/libasl.codec.vaapi.so`（`guest/codec/vaapi/`，同目录提供 `asl_drv_video.so` 符号链接供 `libva` 加载）。**

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器"]
        App["ffmpeg · mpv · GStreamer · Chromium · 录屏"]
        VA["libasl.codec.vaapi.so（guest/codec/vaapi）<br/>asl_drv_video.so 符号链接 · 解码 + VAEntrypointEncSlice 编码"]
        DecNode["/dev/video32（81:32 硬解）"]
        EncNode["/dev/video33（81:33 硬编）"]
        App --> VA --> DecNode & EncNode
        App --> DecNode & EncNode
    end
    subgraph Sentry["2. gVisor Sentry（extensions/v4l2 + hostdev/AhbBroker）"]
        V4L2["V4L2 M2M 解码器 / 编码器<br/>单例断连自动 ensureSingleton('codec') 自愈"]
        Broker["AhbBroker（持久控制 + AHB 侧通道撮合）"]
    end
    DecNode & EncNode --> V4L2
    V4L2 <--> Broker
    subgraph Host["3. Android CodecTrade（runtime/codec，libasl.codec.so）"]
        Srv["CodecServer（&lt;dataDir&gt;/run/codec/video P2P D-Bus dev.asl.Codec1）"]
        Dec["Java VideoDecoderHost（MediaCodec + MediaImageReader）"]
        Enc["Rust NDK AMediaCodec 编码器（每实例独立 GL 工作线程）"]
        Store["LocalFrameStore（同进程 0 跳转码）"]
        Pool["AhbPoolSender / AhbPoolReceiver（framework/media）"]
        Srv --> Dec --> Store --> Enc
        Srv --> Enc
        Store <--> Pool
        Enc <--> Pool
    end
    V4L2 <--> Srv
    Pool <-.->|"持久 AHB 池"| Display["DisplayTrade（ImportedAhbStore / ColorBuffer 导出）"]
    Pool <-.->|"持久 AHB 池"| Camera["CameraTrade（4 槽正向 AHB 池）"]
```

## 节点划分与启动联动

| 标签组合 | `/dev/video32`（硬解） | `/dev/video33`（硬编） | `LIBVA_*` 环境变量 |
| --- | --- | --- | --- |
| 仅 `dev.asl.codec=true`（无头） | 按宿主硬件能力暴露 | 按宿主硬件能力暴露 | 不注入（无 DRM 节点） |
| `dev.asl.display=true`（默认 `AUTO` 联动） | 已装 `split_codec` 且宿主有硬件时暴露；未装 `split_codec` 时静默跳过 | 已装 `split_codec` 且宿主有硬件时暴露；未装 `split_codec` 时静默跳过 | 任一节点就绪时注入 `/mnt/asl/opt/codec/lib/dri` |
| `dev.asl.codec=true` 但未装 `split_codec` | 直接报错 `FeatureNotInstalledException` | 直接报错 `FeatureNotInstalledException` | — |
| `dev.asl.display=true` + `dev.asl.codec=false` | 不暴露 | 不暴露 | 不注入 |
| 宿主机无硬件编解码器 | 静默不暴露（容器正常启动） | 静默不暴露（容器正常启动） | 不注入 |

- **按需自愈**：`CodecTrade` 无活跃连接 60 秒后自动退出释放内存；此后容器内再次 `open("/dev/video32")` 或 `open("/dev/video33")` 遇 `ENOENT`/`ECONNREFUSED` 时，Sentry 经 `SentryHostBinderAdapter.ensureSingleton("codec")` 自动唤醒并重试。
- **单连接配额**：每条连接最多同时持有 4 个编解码实例，防止恶意或泄漏客体耗尽硬件编解码槽位。
- **Checkpoint / Restore**：与 `dev.asl.display` 一致，启用 `dev.asl.codec` 的容器在 Checkpoint/Restore 时显式拒绝。

## 解码路径（`/dev/video32`）

保留经过兼容性验证的 Java 异步 `MediaCodec`（`runtime/codec/kotlin/.../VideoDecoderHost.kt`），仅接受真实硬件解码器（拒绝 `omx.google.*`、`c2.android.*`、`.sw.`、`ffmpeg`，要求 `isHardwareAccelerated && !isSoftwareOnly`），复用 `CodecTrade` 独占进程内的 `QueuedWork` 串行化命令与回调：

| 编解码器 | V4L2 FourCC | VA-API Profile | 输出格式 |
| --- | --- | --- | --- |
| H.264 / AVC | `H264` | Constrained Baseline / Main / High | `NV12` |
| H.265 / HEVC | `HEVC` | Main / Main10 | `NV12`、`P010` |
| VP8 | `VP80` | Version 0–3 | `NV12` |
| VP9 | `VP90` | Profile 0 / Profile 2 | `NV12`、`P010` |
| AV1 | `AV01` | Profile 0（Main） | `NV12`、`P010` |

- **输入与输出**：客体 `OUTPUT` 密封 `memfd` 码流经 UniFFI `&mut [u8]` 零拷贝填入 `MediaCodec` 原生 `DirectByteBuffer`；客体 `libasl.codec.vaapi.so` 在 VA-API 解码提交时由 `VAPictureParameterBuffer*` 确定性合成 Annex-B VPS/SPS/PPS，针对 H.265/HEVC 使用 `num_short_term_ref_pic_sets = 0` / `num_long_term_ref_pics_sps = 0` 并将非 IDR 独立 slice segment header 的 ST-RPS / LT-RPS 段重写为等价内联 RPS（字节对齐后的 CABAC 载荷原样直拷），以确保多参考帧与 B 帧金字塔在有状态硬件解码器上精确重建 DPB 与参考列表；输出经 `asl_media::MediaImageReader` 保持至多 1 帧未取出在途，进入 `LocalFrameStore`；
- **跨进程零拷贝交付**：解码帧经 `AhbPoolSender` 持久池化租借给 `DisplayTrade` 的 `ImportedAhbStore`（物理 `AHardwareBuffer` 仅经侧通道传递一次，每帧仅传 `(pool_id, buf_id, generation)` 与 `acquire_fence`，多方 `release_fence` 经 `SYNC_IOC_MERGE` 合并后归还 `AImage_deleteAsync`）；同进程 `/dev/video32 → /dev/video33` 转码直接命中 `LocalFrameStore`，0 跳跨进程开销。

## 编码路径（`/dev/video33`）

启动期由 Kotlin `MediaCodecList` 一次性探测真实硬件编码器（H.264 / HEVC，要求支持 `COLOR_FormatSurface`，采集最小/最大分辨率与 `widthAlignment`/`heightAlignment`），运行时全在 Rust NDK `AMediaCodec` 执行（严格仅用 API 21–28 符号与 C 字符串键）：

- **每实例独立 GL 工作线程**：创建实例时才初始化 `EglRecordableContext` + `EglBlitter` + `AMediaCodec_createInputSurface` 窗口 `EGLSurface`，空闲零 EGL 显存，单客体阻塞不拖累其他容器；
- **四路输入分发**：
  1. `LocalCodecFrameDmaBuf`：同进程 `/dev/video32 → /dev/video33` 0 跳直读 `LocalFrameStore`；
  2. `PooledExternalDmaBuf`：如 `/dev/video0` 摄像头 HW AHB，经 `AhbPoolReceiver` 零拷贝直连 GLES blit；
  3. `GpuExportableDmaBuf`：Wayland 3D `ColorBuffer` 录屏，先快照 GPU 写围栏再经 `KmsServer` 导出 AHB，并在 `glDrawArrays` 后、`eglSwapBuffers` 前生成的 `release_fence` 经 `ImportReadReleaseFenceFD` 回写 `virtgpu`；
  4. `CPUBackingDmaBuf` / `V4L2_MEMORY_MMAP`：密封 `memfd` `NV12`/`NV12M`/32bpp RGBA 单 Pass GLES 上传（`GL_R8`+`GL_RG8` / RGBA swizzle）；
- **时间与码流契约**：`eglPresentationTimeANDROID` 严格单调纳秒；GOP 帧数按 `if gop <= 1 { 0 } else { max(1, (gop + fps/2)/fps) }` 换算秒；软件缓存 `BUFFER_FLAG_CODEC_CONFIG`（SPS/PPS/VPS）并强制前置到每个 IDR；析构严格按“停止编码器与删除 `AMediaCodec` → 销毁 `EGLSurface` → 释放 `ANativeWindow`”顺序执行。

## 容器内使用示例

```sh
# 查询 V4L2 M2M 解码与编码节点
v4l2-ctl -d /dev/video32 --all
v4l2-ctl -d /dev/video33 --all

# 无头硬编 / 转码（仅需 dev.asl.codec=true）
ffmpeg -f lavfi -i testsrc2=s=1280x720:r=30 -t 3 -pix_fmt nv12 -c:v h264_v4l2m2m out.h264

# 零拷贝硬件解码 + VA-API 转码（需 dev.asl.display=true）
vainfo
mpv --hwdec=vaapi --vo=dmabuf-wayland input.mp4
ffmpeg -hwaccel vaapi -vaapi_device /dev/dri/renderD128 -i input.mp4 -c:v h264_vaapi out.mp4
```
