# 摄像头子系统（CameraX / V4L2 Capture）

[文档目录](../../README.md) · [显示与图形总体架构](../graphics/architecture.md) · [硬件视频编解码](codec.md) · [服务、进程树与管理链](../process/architecture.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/camera/` · `framework/media/` · `bindings/libyuv/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/v4l2/`

**ASL 为开启 `dev.asl.camera=true` 的容器暴露标准 Linux V4L2 Capture 设备 `/dev/video0..N`，由独立按需单例 `CameraService`（归属可选 `split_camera` 分包）基于 CameraX 1.7.0 提供采集服务。** 节点按固定顺序映射（后摄 `video0`、前摄 `video1`、外接摄像头依次递增），元信息查询零开镜、不点亮系统隐私绿点，采集阶段按客体用法确定性选择 CPU `memfd` 或硬件 `AHardwareBuffer` 跨进程零拷贝。

## 整体架构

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

- **按需单例与自愈**：`CameraService` 监听 `{dataDir}/run/camera/camera`（P2P D-Bus `dev.asl.Camera1`，传输规范见[P2P D-Bus 控制面契约](../ipc/native-bindings.md)），支持同镜头多客户端扇出；空闲 60 s 自动退出，断连由 Sentry `EnsureSingleton("camera")` 透明自愈。
- **按需绑定与零空闲占用**：`CameraX` 直接绑定 `CameraService` 自身 `LifecycleOwner`，仅在活跃 `STREAMON` 期间绑定相机与租用 `camera` FGS，停流立即解绑熄灯。
- **双通路输出**：支持面向通用 CPU 处理的 `ImageAnalysis` + `libyuv.so` 密封 `memfd` 通路，以及面向显示与硬编的 `Preview` + `MediaImageReader` 4 槽正向 AHB 池（协议见[跨进程 AHB 缓冲池](codec.md#跨进程-ahb-缓冲池ahbpool)）。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[运行指南](../../guide/running.md#容器能力开关devasl-标签)，动态 FGS 清单聚合与租约机制见[服务、进程树与管理链](../process/architecture.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.camera="true"`（默认关闭） |
| **容器内设备节点** | `/dev/video0..N`（`81:0..N`，后摄 `video0`、前摄 `video1`、外接递增）、`/sys/class/video4linux/video*` 与只读 `/run/udev/data/c81:0..N` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("camera")`、`idleTimeout = 60s`、`retainSelf = true`），归属可选 `split_camera` 分包（保留 CameraX 1.7.0 两个 16 KiB 对齐 JNI 库 `libimage_processing_util_jni.so` 与 `libsurface_util_jni.so`）；缺包抛出 `FeatureNotInstalledException` |
| **权限与 FGS** | `CameraPermission`（`order = 400`）声明 `CAMERA`，仅在 `STREAMON` 边沿实时校验并经 `acquireForegroundService` 租用 `camera` FGS；未授权或冷后台启动被拒立即返回 `-EACCES` |
| **多容器与 Checkpoint** | 共享网络子容器不支持单独开启；启用 `dev.asl.camera` 的容器在 Checkpoint / Restore 阶段显式拒绝（见 `boot/devices.go`） |

## 核心机制与不变量

### 零开镜探测与隐私指示灯控制

- **静态缓存应答元数据**：`CameraService` 启动时仅经 Android `CameraManager` 缓存静态摄像头列表（分辨率、朝向与传感器角度）。容器执行 `open("/dev/video*")`、`QUERYCAP`、`ENUM_FMT`、`ENUM_FRAMESIZES` 与 `S_FMT` 均由缓存直接应答，不打开物理摄像头、不点亮系统隐私绿点。
- **即时熄灯与回收**：最后一个订阅客户端执行 `STREAMOFF` 或断连时，立即切回主线程同步调用 `ProcessCameraProvider.unbindAll()`、注销 `OrientationEventListener` 并释放 `ForegroundLease`，系统绿点零延迟熄灭；空闲满 60 s 后进程自动退出。

### `STREAMON` 确定性 CPU / HW 选路与零拷贝

Camera2 `LIMITED` 设备无法安全同时绑定 `Preview` 与 `ImageAnalysis`。Sentry 在每条 `cameraFD` 队列上跟踪 `hasExportedBuf`（是否调用过 `VIDIOC_EXPBUF`）与 `hasCpuMmap`（是否调用过 `mmap`），在 `STREAMON` 边沿执行唯一确定性选路：

| 客体缓冲使用模式 | 选定宿主模式 | 行为与约束 |
| --- | --- | --- |
| `hasExportedBuf && !hasCpuMmap` 且像素格式为 `NV12` | **`HW_AHB`**（`Preview` + `MediaImageReader`） | 传感器零旋转且尺寸匹配时直通 AHB；否则经专用 GL 线程 `EglBlitter` 一步旋正写入 4 槽正向 AHB 池，并经 `AhbPoolSender` 零拷贝交付 `GraphicsService` / `CodecService`（见[跨进程 AHB 缓冲池](codec.md#跨进程-ahb-缓冲池ahbpool)）。流活跃期调用 `mmap()` 返回 `EINVAL` |
| 其他情况（纯 `MMAP`、`YU12` / `YUYV` 或 `MMAP` + `EXPBUF` 混用） | **`CPU_MEMFD`**（`ImageAnalysis` + `libyuv.so`） | `DirectByteBuffer` 每次 `rewind()` 后同步调用 UniFFI，由 `asl_libyuv` 单步完成旋转、居中裁切缩放与前摄水平镜像，写入预注册密封 `memfd`；若随后调用 `EXPBUF`，导出对应槽位 `memfd` 的 CPU `dma-buf` |

- **提前 `EXPBUF` 与换帧同步**：`VIDIOC_EXPBUF` 支持在 `STREAMON` 前调用，返回的 `dma-buf` 绑定到可变 V4L2 槽位。每次 `DQBUF` 原地更新 `(pool_id, buf_id, generation, acquire_fence)`，`GraphicsService` 据 `(cb_handle, generation)` 触发换帧并回传释放围栏。
- **宿主页对齐不变量**：V4L2 采集队列与 `mmap` 缓冲统一经 `hostdev.HostPageRoundUp` 按宿主页大小（4 KiB / 16 KiB）对齐，详见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)。

## 能力边界与快速示例

- **硬约束**：`HW_AHB` 活跃流拒绝 `mmap()`（`EINVAL`）；未授权 `CAMERA` 或后台无法取得 `camera` FGS 时 `STREAMON` 返回 `-EACCES`；启用摄像头的容器拒绝 Checkpoint / Restore。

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
