# 硬件视频编解码（V4L2 M2M / VA-API）

[文档目录](../../README.md) · [显示与图形总体架构](../graphics/architecture.md) · [摄像头子系统](camera.md) · [服务、进程树与管理链](../process/architecture.md) · [编解码实测](../../results/codec.md)

> 对应代码：`runtime/codec/` · `guest/codec/vaapi/` · `framework/media/` · `framework/foundation/rust/ndk/` · `bindings/libyuv/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/v4l2/`

**ASL 通过独立按需单例 `CodecService`（归属可选 `split_codec` 分包）为容器提供硬件视频解码与编码服务，与 `GraphicsService` 完全解耦。** 只要宿主机具备真实的硬件编解码器，Sentry 就会在容器内暴露 `/dev/video32`（V4L2 M2M 硬解）和 `/dev/video33`（V4L2 M2M 硬编）；配合图形容器使用时，还会自动提供客体 VA-API 驱动 `/mnt/asl/opt/codec/lib/dri/libasl.codec.vaapi.so`（附 `asl_drv_video.so` 软链），并通过 `framework/media` 的持久 `AhbPool` 与显示和摄像头实现零拷贝互通。

## 整体架构

容器内的播放、录屏与转码软件可以直接访问标准 V4L2 M2M 节点（`/dev/video32` 解码、`/dev/video33` 编码）或通过 VA-API 驱动发起请求；Sentry 将请求转发给宿主全局单例 `CodecService`，由手机硬件编解码器处理，并借助持久 AHB 缓冲池与显示、摄像头零拷贝衔接。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器"]
        App["ffmpeg · mpv · GStreamer · Chromium · 录屏"]
        VA["libasl.codec.vaapi.so（asl_drv_video.so · 解码 + VAEntrypointEncSlice）"]
        DecNode["/dev/video32（81:32 硬解）"]
        EncNode["/dev/video33（81:33 硬编）"]
        App --> VA --> DecNode & EncNode
        App --> DecNode & EncNode
    end
    subgraph Sentry["2. gVisor Sentry（extensions/v4l2 + AhbBroker）"]
        V4L2["V4L2 M2M 解码器 / 编码器（断连自动 ensureSingleton 自愈）"]
        Broker["AhbBroker（持久控制 + AHB 侧通道撮合）"]
    end
    DecNode & EncNode --> V4L2
    V4L2 <--> Broker
    subgraph Host["3. Android CodecService（SharedSingleton · libasl.codec.so）"]
        Srv["CodecServer（P2P D-Bus dev.asl.Codec1）"]
        Dec["Java VideoDecoderHost（MediaCodec + MediaImageReader）"]
        Enc["Rust NDK AMediaCodec 编码器（每实例独立 GL 线程）"]
        Store["LocalFrameStore（同进程 0 跳转码）"]
        Pool["AhbPoolSender / AhbPoolReceiver（framework/media）"]
        Srv --> Dec --> Store --> Enc
        Srv --> Enc
        Store <--> Pool
        Enc <--> Pool
    end
    V4L2 <--> Srv
    Pool <-.->|"持久 AHB 池"| Graphics["GraphicsService（ImportedAhbStore / ColorBuffer 导出）"]
    Pool <-.->|"持久 AHB 池"| Camera["CameraService（4 槽正向 AHB 池）"]
```

- **按需单例与断连自愈**：`CodecService` 监听 `{dataDir}/run/codec/video`（P2P D-Bus `dev.asl.Codec1`，传输规范见[P2P D-Bus 控制面契约](../ipc/native-bindings.md)）。服务空闲 60 s 后自动退出；后续容器打开设备节点遇到 `ENOENT` 或 `ECONNREFUSED` 时，Sentry 会通过 `EnsureSingleton("codec")` 自动拉起服务并透明重试。
- **解编双引擎**：解码端由 Java 层的异步 `MediaCodec` 配合 `MediaImageReader` 驱动；编码端则在 Rust 侧基于 NDK `AMediaCodec`（API 21–28）实现，每个编码实例独占一条 GL 工作线程。
- **跨进程零拷贝枢纽**：`CodecService` 通过 `framework/media` 的持久 `AhbPool` 承接摄像头输入与显示输出；如果在同进程内完成硬解转硬编，视频帧直接命中 `LocalFrameStore`，全程零跨进程跳转。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[能力标签字典](../../guide/labels.md)，`SharedSingleton` 与 `ContainerDriver` SPI 机制见[服务、进程树与管理链](../process/architecture.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.codec="true"` 显式开启；开启 `dev.asl.graphics=true` 时默认按 `AUTO` 模式自动联动硬编解码，除非显式设置 `dev.asl.codec=false` 关闭 |
| **容器内设备节点与载荷** | 暴露 `/dev/video32`（`81:32` 硬解）、`/dev/video33`（`81:33` 硬编）、`/sys/class/video4linux/video{32,33}` 与 `/run/udev`。与图形联动且任一节点就绪时，懒挂载 `lib/arm64-v8a/libasl.erofs.features.codec.so` 到 `/mnt/asl/opt/codec/`，并注入 `LIBVA_DRIVER_NAME=asl` 与 `LIBVA_DRIVERS_PATH=/mnt/asl/opt/codec/lib/dri` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("codec")`、`idleTimeout = 60s`、`retainSelf = true`），归属可选 `split_codec` 分包。显式设置 `dev.asl.codec=true` 但缺包时会抛出 `FeatureNotInstalledException`；`AUTO` 自动联动遇缺包时静默跳过 |
| **权限与 FGS** | 不需要运行时危险权限，也不需要专用前台服务（FGS）类型 |
| **多容器与 Checkpoint** | 共享网络子容器不能单独开启硬编解码；启用 `dev.asl.codec` 的容器不支持 Checkpoint / Restore，执行时会被明确拒绝（见 `boot/devices.go`） |

不同标签组合下容器实际看到的节点与环境变量如下：

| 标签组合 | `/dev/video32`（硬解） | `/dev/video33`（硬编） | `LIBVA_*` 环境变量 |
| --- | --- | --- | --- |
| 仅 `dev.asl.codec=true`（无头） | 按宿主硬件能力暴露 | 按宿主硬件能力暴露 | 不注入（无 DRM 节点） |
| `dev.asl.graphics=true`（默认 `AUTO` 联动） | 已装 `split_codec` 且有硬件时暴露；缺包静默跳过 | 已装 `split_codec` 且有硬件时暴露；缺包静默跳过 | 任一节点就绪时注入 `/mnt/asl/opt/codec/lib/dri` |
| `dev.asl.graphics=true` + `dev.asl.codec=false` | 不暴露 | 不暴露 | 不注入 |
| 宿主机无硬件编解码器 | 静默不暴露，容器正常启动 | 静默不暴露，容器正常启动 | 不注入 |

## 核心机制与不变量

### 跨进程 AHB 缓冲池（AhbPool）

显示（`GraphicsService`）、编解码（`CodecService`）与摄像头（`CameraService`）分属不同进程。为了避免视频帧在进程间反复拷贝，三方统一采用 `framework/media` 的持久 `AhbPool` 协议，并由 Sentry 的 `hostdev/AhbBroker` 撮合建链：

- **一次传句柄，逐帧传代次**：生产者通过 `AhbPoolSender` 与消费者 `AhbPoolReceiver`（如 `GraphicsService` 中的 `ImportedAhbStore`）建立持久缓冲池。物理 `AHardwareBuffer` 只在建池或扩容时通过侧通道传递一次；正常播放或录制时，每帧只需交换轻量的 `(pool_id, buf_id, generation)` 标识与 `acquire_fence`。
- **多方释放围栏合并**：同一帧可能同时被多个消费者读取。各方返回的 `release_fence` 会通过内核 `SYNC_IOC_MERGE` 合并，等全部消费者都读完后，再交还给 `AImage_deleteAsync` 或帧池复用。
- **同进程零跳转与宿主页对齐**：同进程内的 `/dev/video32 → /dev/video33` 转码直接命中 `LocalFrameStore`，跳过跨进程池传。V4L2 队列槽位、`NV12M` 平面偏移与 `mmap` 缓冲统一通过 `hostdev.HostPageRoundUp` 按宿主页大小（4 KiB / 16 KiB）对齐，详见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)。

### 硬件解码路径（`/dev/video32`）

容器向 `/dev/video32` 写入压缩码流后，解码端由 Java 层的异步 `MediaCodec`（`VideoDecoderHost`）送入硬件解码器。宿主只接受真实硬件解码器（要求 `isHardwareAccelerated && !isSoftwareOnly`，直接拒绝 `omx.google.*`、`c2.android.*`、`.sw.` 与 `ffmpeg`），并由 `CodecService` 进程内的 `QueuedWork` 串行化全部命令与回调：

| 编解码器 | V4L2 FourCC | VA-API Profile | 输出格式 |
| --- | --- | --- | --- |
| H.264 / AVC | `H264` | Constrained Baseline / Main / High | `NV12` |
| H.265 / HEVC | `HEVC` | Main / Main10 | `NV12`、`P010` |
| VP8 | `VP80` | Version 0–3 | `NV12` |
| VP9 | `VP90` | Profile 0 / Profile 2 | `NV12`、`P010` |
| AV1 | `AV01` | Profile 0（Main） | `NV12`、`P010` |

- **输入零拷贝、非实时调度与输出排队**：
  - 容器 `OUTPUT` 队列中的密封 `memfd` 码流通过 UniFFI `&mut [u8]` 零拷贝直填到 `MediaCodec` 的 `DirectByteBuffer`。
  - 解码配置采用非实时优先级（`KEY_PRIORITY = 1`）搭配 `KEY_OPERATING_RATE` 升频，以便与编码端共享 VPU 带宽预算，而不去抢占严格的实时硬件配额。
  - 解码输出经 `asl_media::MediaImageReader` 最多保留 1 帧未取出的在途图像，并登记到 `LocalFrameStore`。
- **VA-API HEVC 内联 RPS 改写**：`libasl.codec.vaapi.so` 根据 `VAPictureParameterBuffer*` 确定性合成 Annex-B 格式的 VPS/SPS/PPS。针对 HEVC，驱动会令 `num_short_term_ref_pic_sets = 0` 与 `num_long_term_ref_pics_sps = 0`，把非 IDR 独立 slice segment header 中的 ST-RPS/LT-RPS 重写为等价的内联 RPS（字节对齐后原样直拷 CABAC 载荷）。这样能保证多参考帧与 B 帧金字塔在有状态硬件解码器上精确重建 DPB。

### 硬件编码路径（`/dev/video33`）

服务启动时，Kotlin 侧通过 `MediaCodecList` 一次性探测支持 `COLOR_FormatSurface` 的真实硬件编码器（H.264 与 HEVC），记录它们的分辨率上下限与宽高对齐规则。真正进入编码运行期后，全部逻辑都在 Rust 侧通过 NDK `AMediaCodec` 执行（严格限定使用 API 21–28 符号与 C 字符串键）：

- **每实例独立 GL 工作线程**：只有创建编码实例时才初始化 `EglRecordableContext`、`EglBlitter` 与 `AMediaCodec_createInputSurface` 对应的 `EGLSurface`。空闲时不占用任何 EGL 显存，单个容器的编码阻塞也不会拖累其他容器。
- **四路输入分发**：根据输入帧来源自动选择零拷贝或单 Pass 上传路径：

| 输入类型 | 来源与零拷贝路径 |
| --- | --- |
| `LocalCodecFrameDmaBuf` | 同进程 `/dev/video32 → /dev/video33` 转码，直接读取 `LocalFrameStore`，零跨进程跳转 |
| `PooledExternalDmaBuf` | `/dev/video0` 摄像头等外部硬件 AHB，通过 `AhbPoolReceiver` 直连 `EglBlitter` |
| `GpuExportableDmaBuf` | Wayland 3D `ColorBuffer` 录屏：先快照 GPU 写围栏并通过 `KmsServer` 导出 AHB，在 `glDrawArrays` 之后、`eglSwapBuffers` 之前导出 `release_fence`，经 `ImportReadReleaseFenceFD` 回写给 `virtgpu` |
| `CPUBackingDmaBuf` / `V4L2_MEMORY_MMAP` | 密封 `memfd` 的 `NV12`/`NV12M` 以及 6 种 32bpp 打包格式（`ABGR32`/`XBGR32`/`ARGB32`/`XRGB32`/`RGBA32`/`RGBX32`，对应 FourCC 为 `AR24`/`XR24`/`BA24`/`BX24`/`AB24`/`XB24`），经单 Pass GLES 上传（`GL_R8` + `GL_RG8` 或 RGBA swizzle） |

- **队列、色彩、裁切与码流不变量**：
  - **并发调度与 Capture 槽位下限**：编码端同样采用非实时优先级（`priority = 1`）搭配 `operating-rate`，支持同机并发 1080p60 解编转码。`/dev/video33` 的 `V4L2_CID_MIN_BUFFERS_FOR_CAPTURE` 以及非零 `VIDIOC_REQBUFS(CAPTURE)` 强制不低于 16 槽（`encMinCaptureBufs = 16`），确保默认 FFmpeg `h264_v4l2m2m`/`hevc_v4l2m2m` 在收尾排空阶段零丢帧。
  - **色彩矩阵与 Surface dataspace 对齐**：
    - `/dev/video32` 与 `/dev/video33` 开箱时的 `VIDIOC_G_FMT` 和无尺寸 `VIDIOC_TRY_FMT` 均保持 `V4L2_COLORSPACE_DEFAULT`，避免探测顺序污染后续标清（SD）编码格式。`/dev/video33` 仅在 `VIDIOC_S_FMT(OUTPUT)` 时按调用方声明或分辨率（高清 HD 用 BT.709，标清 SD 用 BT.601）解析源色彩，再由 `EglBlitter` 将 NV12 解码为准确的 Full-Range sRGB。
    - 针对 `COLOR_FormatSurface`（`RGBA_8888 → 硬件 YUV`）输出侧，会在 `eglCreateWindowSurface` 之后调用 `ANativeWindow_setBuffersDataSpace`（API 28），并与 `AMediaFormat` 的 VUI 同步如实设为 **BT.601 Limited**（默认 `0x10c40000` / `smpte170m`；若请求 PAL 则用 `0x10c20000` / `bt470bg`）。这样既消除了高通 `QC2C2DEngine` 固定按 BT.601 转换却写 BT.709 VUI 的色彩错配，也兼容遵循 dataspace 的其他 SoC。
  - **0 跳转码可见尺寸裁切**：
    - `libasl.codec.vaapi.so` 进行同进程 `/dev/video32 → /dev/video33` 零跨进程跳转转码时，优先按编码上下文的显示尺寸配置编码器（例如 H.264 经 `VAEncSequenceParameterBufferH264` 裁切偏移恢复的 `1920×1080`）。如果解码器输出的是未裁切的宏块/CTU 对齐缓冲（如 `1920×1088`，差值 ≤ 64 px），`CodecService` 会按左上角 1:1 裁切，避免挤压填充带。
    - 针对 HEVC，libva 的 `VAEncSequenceParameterBufferHEVC` 不携带一致性窗口裁切字段；因此当 FFmpeg 向 `vaCreateContext` 传入 CTU 对齐高度（如 `1920×1088`）时，编码输出会保留该对齐高度（`1920×1088`）。
  - **时间、CSD 与析构顺序**：`eglPresentationTimeANDROID`（ns）严格单调递增；GOP 按 `if gop <= 1 { 0 } else { max(1, (gop + fps/2) / fps) }` 换算为秒；软件层缓存 `BUFFER_FLAG_CODEC_CONFIG`（SPS/PPS/VPS）并前置到每个 IDR 帧。实例析构严格按「停止并删除 `AMediaCodec` → 销毁 `EGLSurface` → 释放 `ANativeWindow`」的顺序执行。

## 能力边界与快速示例

- **不降级软件编解码**：宿主机没有硬件编解码器时，直接静默不暴露节点，不降级为软件编解码。
- **并发与无头边界**：单条连接最多同时持有 4 个编解码实例；无头模式（未开启图形）不会注入 `LIBVA_*`。
- **不支持快照**：启用 `dev.asl.codec` 的容器不支持 Checkpoint / Restore。

```sh
# 查询 V4L2 M2M 解码与编码节点
v4l2-ctl -d /dev/video32 --all
v4l2-ctl -d /dev/video33 --all

# 无头硬编（仅需 dev.asl.codec=true）
ffmpeg -f lavfi -i testsrc2=s=1280x720:r=30 -t 3 -pix_fmt nv12 -c:v h264_v4l2m2m out.h264

# 零拷贝硬解 + VA-API 转码（需 dev.asl.graphics=true）
vainfo
mpv --hwdec=vaapi --vo=dmabuf-wayland input.mp4
ffmpeg -hwaccel vaapi -vaapi_device /dev/dri/renderD128 -i input.mp4 -c:v h264_vaapi out.mp4
```
