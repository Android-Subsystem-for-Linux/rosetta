# 摄像头子系统（CameraX / V4L2 Capture）

[文档目录](../../README.md) · [图形与显示架构](../graphics/architecture.md) · [硬件视频编解码](codec.md) · [进程树与动态 FGS](../process/architecture.md#前台服务通知与插件化动态-fgs-租约) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/camera/` · `framework/media/` · `bindings/libyuv/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/v4l2/`

**ASL 为开启 `--label dev.asl.camera=true` 的容器暴露标准 Linux V4L2 Capture 设备 `/dev/video0..N`，由独立的按需单例 `CameraService` 基于 CameraX 1.7.0 提供采集服务。** 节点按固定顺序映射（后摄 `video0`、前摄 `video1`、外接摄像头依次递增），同时支持 CPU `MMAP` 与硬件 `AHardwareBuffer` 跨进程零拷贝。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器"]
        App["v4l2-ctl · ffmpeg · GStreamer · OpenCV · 浏览器"]
        Node["/dev/video0..N（字符设备 81:0..N）<br/>/sys/class/video4linux · /run/udev/data/c81:0..N"]
        App --> Node
    end
    subgraph Sentry["2. gVisor Sentry（extensions/v4l2）"]
        CamDev["cameraFD：元数据零开镜 · STREAMON 确定性 CPU/HW 选路<br/>单例断连自动 ensureSingleton('camera') 自愈"]
    end
    Node --> CamDev
    subgraph Host["3. Android CameraService（runtime/camera，libasl.camera.so）"]
        Srv["CameraServer（&lt;dataDir&gt;/run/camera/camera P2P D-Bus dev.asl.Camera1）<br/>同镜头多客户端扇出 · UniFFI CameraHost 异步回调"]
        CX["CameraX 1.7.0（直接绑定 CameraService LifecycleOwner）<br/>仅 STREAMON 绑定，STREAMOFF 立即 unbindAll()"]
        CPU["CPU 通路：ImageAnalysis → libyuv.so 旋正/裁切缩放 → 预映射密封 memfd"]
        HW["HW 通路：Preview → MediaImageReader → 4 槽正向 AHB 池 → AhbPoolSender"]
        CX --> CPU & HW --> Srv
    end
    CamDev <--> Srv
    CX -.->|"ForegroundLease (CAMERA)"| Sup["SupervisorService (:supervisor)"]
    HW -.->|"持久 AHB 池"| Consumers["GraphicsService / CodecService"]
```

## 权限、隐私指示灯与零空闲占用

`CameraService` 与 `libasl.camera.so` 归属可选 **`split_camera`** Split APK（`SharedSingleton`，空闲超时 `60s`），经 `CameraDriver` `@AutoService(ContainerDriver::class)` 接入 `SentryService`。未安装 `split_camera` 时，请求 `dev.asl.camera=true` 直接抛出 `FeatureNotInstalledException`。

- **零开镜探测**：`CameraService` 启动时仅经 Android `CameraManager` 缓存静态摄像头列表（分辨率、朝向与传感器角度）。`open("/dev/video*")`、`QUERYCAP`、`ENUM_FMT`、`ENUM_FRAMESIZES` 与 `S_FMT` 均由缓存应答，不打开硬件摄像头、不点亮系统绿点。
- **权限声明与总览**：模块自身声明 `CAMERA`、`FOREGROUND_SERVICE_CAMERA` 与 `service_fgs_types = ["camera"]`，由 `bazel/rules/fgs_manifest.bzl` 自动聚合至 `SupervisorService`（移除模块即自动剥离）。`CameraPermission`（`order = 400`）向统一权限总览报告授权状态并按需委托系统申请。
- **`STREAMON` 实时门禁与 FGS 租约**：实际 `STREAMON` 边沿实时校验 `checkSelfPermission(CAMERA)`，并经 `acquireForegroundService(FOREGROUND_SERVICE_TYPE_CAMERA)` 租用摄像头前台服务类型；未授权或冷后台启动被拒立即返回 `-EACCES`。
- **立即熄灯与空闲退出**：最后一个订阅客户端 `STREAMOFF` 或断连时，立即切回主线程同步执行 `ProcessCameraProvider.unbindAll()`、注销 `OrientationEventListener` 并释放 `ForegroundLease`；空闲 60 秒后进程自动退出。

## `STREAMON` 确定性 CPU / HW 选路

Camera2 `LIMITED` 设备无法安全同时绑定 `Preview` 与 `ImageAnalysis`。Sentry 在每条 `cameraFD` 队列上跟踪 `hasExportedBuf`（是否调用过 `VIDIOC_EXPBUF`）与 `hasCpuMmap`（是否调用过 `mmap`），在 `STREAMON` 时执行唯一确定性选路：

| 客体缓冲使用模式 | 选定宿主模式 | 行为与约束 |
| --- | --- | --- |
| `hasExportedBuf && !hasCpuMmap` 且像素格式为 `NV12` | **`HW_AHB`**（`Preview` + `MediaImageReader`） | 传感器零旋转且尺寸匹配时直通 AHB；否则经专用 GL 线程 `EglBlitter` 一步旋正写入 4 槽正向 AHB 池，并经 `AhbPoolSender` 零拷贝交付 `GraphicsService` / `CodecService`。流活跃期调用 `mmap()` 返回 `EINVAL` |
| 其他情况（纯 `MMAP`、`YU12` / `YUYV` 或 `MMAP` + `EXPBUF` 混用） | **`CPU_MEMFD`**（`ImageAnalysis` + `libyuv.so`） | `DirectByteBuffer` 每次 `rewind()` 后同步调用 UniFFI，由 `asl_libyuv` 单步完成旋转、居中裁切缩放与前摄水平镜像，写入预注册密封 `memfd`；若随后调用 `EXPBUF`，导出对应槽位 `memfd` 的 CPU `dma-buf` |

- **提前 `EXPBUF` 与换帧同步**：`VIDIOC_EXPBUF` 支持在 `STREAMON` 前调用，返回的 `dma-buf` 绑定到可变 V4L2 槽位。每次 `DQBUF` 原地更新 `(pool_id, buf_id, generation, acquire_fence)`，由 `GraphicsService` 的 `SurfaceControlPresenter` 按缓冲句柄与代次 `(cb_handle, generation)` 触发换帧并回传释放围栏。
- **16 KB 原生库保留**：`runtime/camera/kotlin` 明确设置 `enable_hilt = False`，完整保留 CameraX 1.7.0 AAR 内 16 KB 对齐的 `libimage_processing_util_jni.so` 与 `libsurface_util_jni.so`，由 `apk_audit_test` 与 `aab_audit_test` 门禁守护。

## 容器内使用示例

```sh
# 列出虚拟摄像头节点与支持的像素格式
v4l2-ctl --list-devices
v4l2-ctl -d /dev/video0 --list-formats-ext

# 摄像头直连硬件编码零拷贝录制（需 dev.asl.camera=true 与 dev.asl.codec=true）
gst-launch-1.0 v4l2src device=/dev/video0 io-mode=dmabuf ! \
  video/x-raw,format=NV12,width=1280,height=720,framerate=30/1 ! \
  v4l2h264enc ! h264parse ! matroskamux ! filesink location=cam.mkv

# FFmpeg 抓拍单帧（CPU MMAP 通路）
ffmpeg -f v4l2 -input_format nv12 -video_size 1280x720 -i /dev/video0 -frames:v 1 frame.jpg
```
