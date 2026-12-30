# 摄像头子系统（CameraX / V4L2 Capture）

[文档目录](../../README.md) · [显示与图形总体架构](../graphics/architecture.md) · [硬件视频编解码](codec.md) · [服务、进程树与管理链](../process/architecture.md) · [编解码与摄像头实测](../../results/codec.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/camera/` · `framework/media/` · `bindings/libyuv/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/v4l2/`

**ASL 为开启 `dev.asl.camera=true` 的容器暴露标准 Linux V4L2 采集设备 `/dev/video0..N`，由独立的按需单例 `CameraService`（归属可选 `split_camera` 分包）基于 CameraX 1.7.0 提供采集能力。** 设备号按固定顺序映射：主后置摄像头固定为 `video0`，主前置固定为 `video1`，其余辅助与外接摄像头依次递增。只查询摄像头参数时不会打开真实相机，也不会点亮系统隐私绿点；真正开始取流时，系统再根据容器的缓冲用法，确定性地选择 CPU 共享内存（`memfd`）或硬件 `AHardwareBuffer` 跨进程零拷贝。

## 整体架构

容器内的相机应用打开 `/dev/video0..N` 后，V4L2 控制请求通过 Sentry 转发给宿主的全局单例 `CameraService`。真正启动取流时，服务通过 CameraX 1.7.0 采集画面，并按容器用法走 CPU `memfd` 或硬件 AHB 零拷贝通路交付。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器"]
        App["v4l2-ctl · ffmpeg · GStreamer · OpenCV · 浏览器"]
        Node["/dev/video0..N（81:0..N）· /sys/class/video4linux · /run/udev"]
        App --> Node
    end
    subgraph Sentry["2. gVisor Sentry（extensions/v4l2）"]
        CamDev["cameraFD（元数据零开镜 · STREAMON 确定性选路 · ensureSingleton 自愈）"]
    end
    Node --> CamDev
    subgraph Host["3. Android CameraService（SharedSingleton · libasl.camera.so）"]
        Srv["CameraServer（P2P D-Bus dev.asl.Camera1 · 多客户端扇出）"]
        CX["CameraX 1.7.0（绑定 CameraService LifecycleOwner · STREAMON 绑定）"]
        CPU["CPU 通路（ImageAnalysis → libyuv.so 旋正/缩放 → 密封 memfd）"]
        HW["HW 通路（Preview → MediaImageReader → 4 槽正向 AHB 池）"]
        CX --> CPU & HW --> Srv
    end
    CamDev <--> Srv
    CX -.->|"ForegroundLease (CAMERA)"| Sup["SupervisorService (:supervisor)"]
    HW -.->|"AhbPoolSender"| Consumers["GraphicsService / CodecService"]
```

- **按需单例与断连自愈**：`CameraService` 监听 `{dataDir}/run/camera/camera`（P2P D-Bus `dev.asl.Camera1`，传输规范见[P2P D-Bus 控制面契约](../ipc/native-bindings.md)），支持同一个镜头同时向多个客户端扇出画面。服务空闲 60 s 后自动退出；若后续容器访问时连接断开，Sentry 会通过 `EnsureSingleton("camera")` 自动拉起服务并透明重连。
- **按需绑定与即时熄灯**：`CameraX` 直接绑定在 `CameraService` 自身的 `LifecycleOwner` 上，只有在活跃的 `STREAMON` 期间才会绑定物理相机并租用 `camera` FGS；一旦停止取流，立即解绑相机并熄灭绿点。
- **双通路输出**：面向通用 CPU 处理（如 OpenCV、FFmpeg）走 `ImageAnalysis` + `libyuv.so` 密封 `memfd` 通路；面向显示预览与硬件编码，则走 `Preview` + `MediaImageReader` 的 4 槽正向 AHB 缓冲池（协议详见[跨进程 AHB 缓冲池](codec.md#跨进程-ahb-缓冲池ahbpool)）。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[能力标签字典](../../guide/labels.md)，动态 FGS 清单聚合与租约机制见[服务、进程树与管理链](../process/architecture.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.camera="true"`（默认关闭） |
| **容器内设备节点** | `/dev/video0..N`（`81:0..N`，主后摄 `video0`、主前摄 `video1`、其余辅助/外接摄像头依次递增）、`/sys/class/video4linux/video*` 与只读 `/run/udev/data/c81:0..N` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("camera")`、`idleTimeout = 60s`、`retainSelf = true`），归属可选 `split_camera` 分包（内含 CameraX 1.7.0 的两个 16 KiB 对齐 JNI 库 `libimage_processing_util_jni.so` 与 `libsurface_util_jni.so`）；未安装分包时抛出 `FeatureNotInstalledException` |
| **权限与 FGS** | `CameraPermission`（`order = 400`）声明 `CAMERA` 权限，仅在调用 `STREAMON` 启动取流时实时校验，并通过 `acquireForegroundService` 租用 `camera` FGS；若未授权或冷后台启动被拒，立即返回 `-EACCES` |
| **多容器与 Checkpoint** | 共享网络子容器不能单独开启摄像头；启用 `dev.asl.camera` 的容器不支持 Checkpoint / Restore，执行时会被明确拒绝（见 `boot/devices.go`） |

## 核心机制与不变量

### 零开镜探测与隐私指示灯控制

浏览器、GStreamer 等 Linux 应用启动时常常会自动扫描所有 `/dev/video*` 设备来列出支持的格式。为了避免每次枚举都打开物理相机并闪亮系统隐私灯，ASL 将元数据查询与真实采集严格拆分：

- **静态缓存直接应答元数据**：`CameraService` 启动时只通过 Android `CameraManager` 缓存一份静态摄像头列表（包含分辨率、朝向与传感器角度）。容器执行 `open("/dev/video*")`、`QUERYCAP`、`ENUM_FMT`、`ENUM_FRAMESIZES` 与 `S_FMT` 时，均直接由这份缓存应答，不打开物理摄像头，也不会点亮系统隐私绿点。
- **停流即时熄灯与空闲退出**：最后一个订阅客户端执行 `STREAMOFF` 或断开连接时，服务会立刻切回主线程同步调用 `ProcessCameraProvider.unbindAll()`、注销 `OrientationEventListener` 并释放 `ForegroundLease`，系统隐私绿点零延迟熄灭；空闲满 60 s 后进程自动退出。

### `STREAMON` 确定性 CPU / HW 选路与零拷贝

Android 的 Camera2 `LIMITED` 级别设备无法稳定同时绑定 `Preview` 和 `ImageAnalysis` 两条管线。因此，Sentry 会在每条 `cameraFD` 队列上记录容器是否调用过 `VIDIOC_EXPBUF`（`hasExportedBuf`）和 `mmap`（`hasCpuMmap`），并在 `STREAMON` 启动取流时确定性地选择唯一一条宿主通路：

| 客体缓冲使用模式 | 选定宿主模式 | 行为与约束 |
| --- | --- | --- |
| `hasExportedBuf && !hasCpuMmap` 且像素格式为 `NV12` | **`HW_AHB`**（`Preview` + `MediaImageReader`） | 传感器零旋转且尺寸一致时直接透传 AHB；否则由专用 GL 线程 `EglBlitter` 一步旋正并写入 4 槽正向 AHB 池，再通过 `AhbPoolSender` 零拷贝交付给 `GraphicsService` 或 `CodecService`（详见[跨进程 AHB 缓冲池](codec.md#跨进程-ahb-缓冲池ahbpool)）。流活跃期间调用 `mmap()` 会返回 `EINVAL` |
| 其他情况（纯 `MMAP`、`YU12` / `YUYV` 或 `MMAP` + `EXPBUF` 混用） | **`CPU_MEMFD`**（`ImageAnalysis` + `libyuv.so`） | `DirectByteBuffer` 每次 `rewind()` 后同步调用 UniFFI，由 `asl_libyuv` 单步完成旋转、居中裁切缩放与前摄水平镜像，并写入预注册的密封 `memfd`。如果容器随后调用 `EXPBUF`，则导出对应槽位 `memfd` 的 CPU `dma-buf` |

- **提前 `EXPBUF` 与换帧同步**：允许容器在 `STREAMON` 之前调用 `VIDIOC_EXPBUF`，返回的 `dma-buf` 会绑定到可变 V4L2 槽位上。随后每次 `DQBUF` 原地更新 `(pool_id, buf_id, generation, acquire_fence)`，`GraphicsService` 依据 `(cb_handle, generation)` 触发换帧并回传释放围栏。
- **宿主页对齐不变量**：V4L2 采集队列与 `mmap` 缓冲统一通过 `hostdev.HostPageRoundUp` 按宿主页大小（4 KiB / 16 KiB）对齐，详见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)。

## 能力边界与快速示例

- **`HW_AHB` 禁止映射**：`HW_AHB` 活跃流期间调用 `mmap()` 会直接返回 `EINVAL`。
- **权限与后台限制**：未授予 `CAMERA` 权限，或在后台无法取得 `camera` FGS 时，`STREAMON` 会直接返回 `-EACCES`。
- **不支持快照**：启用摄像头的容器不支持 Checkpoint / Restore。

```sh
# 列出虚拟摄像头节点与支持的像素格式
v4l2-ctl --list-devices
v4l2-ctl -d /dev/video0 --list-formats-ext

# 摄像头直连硬件编码零拷贝录制（需 dev.asl.camera=true 与 dev.asl.codec=true）
gst-launch-1.0 -e v4l2src device=/dev/video0 io-mode=dmabuf ! \
  video/x-raw,format=NV12,width=1280,height=720,framerate=30/1 ! \
  v4l2h264enc output-io-mode=dmabuf-import ! h264parse ! matroskamux ! filesink location=cam.mkv

# FFmpeg 抓拍单帧（CPU MMAP 通路）
ffmpeg -f v4l2 -input_format nv12 -video_size 1280x720 -i /dev/video0 -frames:v 1 frame.jpg
```
