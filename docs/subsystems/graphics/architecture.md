# 显示与图形总体架构

[文档目录](../../README.md) · [原生桌面与输入法接入](desktop.md) · [渲染栈](rendering.md) · [硬件视频编解码](../media/codec.md) · [摄像头](../media/camera.md) · [音频](../media/audio.md) · [真机性能](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/graphics/` · `runtime/graphics/assets/` · `app/graphics/` · `contracts/parcel/graphics/` · `contracts/abi/rust/kms/` · `contracts/abi/rust/input/` · `runtime/sentry/go/pkg/sentry/extensions/virtgpu/`

**宿主 `GraphicsService` 为每个启用图形的容器派生独立 Android Employee 进程，提供虚拟 DRM/KMS 显示、Linux `evdev` 输入与硬件 GPU 加速服务。** 宿主不运行 Wayland 合成器或窗口管理器：容器内的未修改原生桌面合成器以 DRM Master 身份独占 `/dev/dri/card0`，经零拷贝扫描输出至 Android 屏幕。

- **虚拟硬件与渲染服务**：`GraphicsService` 集中承载 4 平面 Atomic KMS（`KmsServer`）、4 节点 `evdev` 输入集线器（`InputHub`）、客体会话代理桥（`AgentBridge`）、多线程 Kumquat GPU 服务、跨进程外部 AHB 管理（`ImportedAhbStore`）与分层呈现管线。
- **独立媒体服务互通**：硬件视频编解码与摄像头采集分别解耦至按需单例 `CodecService` 与 `CameraService`，通过持久池化 `AHardwareBuffer` 与 `GraphicsService` 跨进程零拷贝交换帧缓冲。
- **纯标准 Linux 协议面**：容器按需组合 `--label dev.asl.{graphics,codec,camera,audio}=true`，通过 `/dev/dri/{card0,renderD128}`、`DMA-BUF`、`sync_file` / `drm_syncobj`、`/dev/input/event0..3`、`NETLINK_KOBJECT_UEVENT`、`/sys/class/{drm,input,video4linux}`、`/run/udev/`、EGL/GBM/GLES、桌面 OpenGL、Vulkan、V4L2 与 VA-API 驱动宿主硬件，不引入私有显示协议或软件渲染回退。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器（/mnt/asl/）"]
        Comp["未修改原生桌面合成器<br/>Phosh（phoc）· Plasma Mobile（KWin 6）· GNOME Shell（Mutter）<br/>+ 原生 Xwayland"]
        Agent["asl-guest-agent（纯 Rust）<br/>login1 · IM v2/v1 · IBus · XIM · 剪贴板"]
        GLVK["libasl.graphics.{egl,gbm}.so · libGLESv2_emulation.so<br/>libmobileglues.so / Zink · libasl.graphics.vulkan.so · libasl.codec.vaapi.so"]
        Comp --> GLVK
        Comp <-->|"Wayland / D-Bus / XIM"| Agent
    end
    subgraph Sentry["2. gVisor Sentry（runtime/sentry/go）"]
        KMSDev["/dev/dri/card0（226:0）· renderD128（226:128）<br/>4 平面 Atomic KMS · EDID · sync_file · uevent"]
        Evdev["/dev/input/event0..3（13:64..67）<br/>触控 · 键盘 · 相对鼠标 · 绝对指点"]
        V4L2["/dev/video0..N（摄像头）· /dev/video32（硬解）· /dev/video33（硬编）<br/>V4L2 Capture / M2M + AhbBroker"]
    end
    Comp --> KMSDev & Evdev
    GLVK --> KMSDev & V4L2
    subgraph Host["3. Android 媒体与显示 Employee 进程"]
        KMSSrv["GraphicsService：KmsServer（&lt;dir&gt;/kms）<br/>4 平面提交 · Dumb AHB · 3D ColorBuffer AHB 导出"]
        InHub["GraphicsService：InputHub + AgentBridge"]
        KQ["GraphicsService：KumquatServer + libgfxstream_backend.so"]
        REG["GraphicsService：SyncobjRegistry · ImportedAhbStore"]
        PRES["GraphicsService：VsyncPresenter（Tier 1/2）"]
        CODEC["CodecService（SharedSingleton）<br/>Java 硬解 · Rust NDK 硬编 · LocalFrameStore"]
        CAM["CameraService（SharedSingleton）<br/>CameraX 1.7.0 · CPU memfd · 4 槽正向 AHB 池"]
        KQ --> REG
        KMSSrv <--> REG
        KMSSrv --> PRES
        CODEC -.->|"AhbPoolSender / Receiver"| REG
        CAM -.->|"AhbPoolSender"| REG & CODEC
    end
    KMSDev --> KMSSrv & KQ
    Evdev --> InHub
    Agent -->|"P2P D-Bus dev.asl.GraphicsAgent1"| InHub
    V4L2 --> CODEC & CAM
    PRES --> Surface["DisplayScreen / SurfaceFlinger HWC"]
```

图形、显示与关联媒体专题按职责分布在 `graphics/` 与 `media/` 两个子域：

- 本文（`graphics/`）：独占虚拟 DRM/KMS 架构、分层呈现、显式同步、前台显示客户端层与跨进程 AHB 互通
- [原生桌面、输入法与剪贴板接入](desktop.md)：虚拟 DRM/KMS、`evdev` / `udev` 热插拔、`asl-guest-agent` 与三大原生桌面及 Xwayland 接入
- [渲染栈（Vulkan / Zink / MobileGlues / EGL / Box64）](rendering.md)：Vulkan 1.1–1.4 能力探测、桌面 GL 双路径、EGL/GBM/GLES 与 x86_64 隔离
- 独立媒体服务（`media/`）：[硬件视频编解码](../media/codec.md)（`CodecService`）、[摄像头子系统](../media/camera.md)（`CameraService`）与[音频子系统](../media/audio.md)（`AudioService`）
- 真机测量结果见[图形与桌面渲染实测](../../results/graphics-and-desktop.md)与[音频实测](../../results/audio.md)。

## 宿主无头渲染与按 API 分层呈现

`libgfxstream_backend.so` 不持有宿主 `ANativeWindow`，也不创建窗口 `EGLSurface` 或运行上游 AEMU `CompositorGl` 与 `FrameBuffer::post()`。它仅执行客体 GLES/Vulkan 渲染命令，并将 3D `ColorBuffer` 导出为带 `AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY` 标志的 `AHardwareBuffer`。屏幕呈现与窗口附着由 `runtime/graphics/rust/server/src/vsync.rs` 独占线程 `asl-vsync` 基于 `ALooper` 与 `AChoreographer` 分层驱动：

| 呈现层级 | 适用范围 | 合成与扫描输出机制 | 同步与释放语义 |
| --- | --- | --- | --- |
| **Tier 1：`SurfaceControlPresenter`（API 31+）** | Android 12+ 默认主路径 | `ASurfaceControl` + `ASurfaceTransaction` 原子提交，HWC `DEVICE` 硬件 Overlay 零拷贝直扫，支持刷新率投票 | `setBuffer` 透传内核 acquire fence；`OnCommit` 锁存即发翻页完成实现单 VSYNC 流水线化，旧缓冲待 `OnComplete` 返回真实 `latchTime` 与硬件 `previousReleaseFenceFd` 再释放 |
| **Tier 1：`SurfaceControlPresenter`（API 29–30）** | Android 10–11 默认主路径 | 与 API 31+ 共用同一 `ASurfaceControl` 硬件 Overlay 管线；API 30 支持刷新率投票 | `setBuffer` 透传 acquire fence；在 `OnComplete` 单阶段完成翻页事件回报与旧缓冲释放 |
| **Tier 2：`NativeEglPresenter`** | 超硬件层数上限、非 SurfaceFlinger 窗口或 `debug.asl.presenter=egl` | 独立 `EGLContext` 单 Pass `samplerExternalOES` 硬件合成，支持 `eglSwapBuffersWithDamageKHR` 局部脏区提交 | 经 `EGL_ANDROID_native_fence_sync` 在 GPU 侧等待 acquire fence 并导出绘制完成 release `sync_file` |

呈现层细节与调度策略：

- **平面与硬件 Overlay 映射**：虚拟 KMS 向客体暴露 4 个 DRM 平面（`Primary` + 2×`Overlay` + `Cursor`），`SurfaceControlPresenter` 内部最多容纳 `MAX_HW_OVERLAY_LAYERS = 8` 层硬件 Overlay；超出该上限或窗口为 `SurfaceTexture` 等非 SurfaceFlinger 载体时自动降级至 Tier 2。
- **格式直通与脏区**：`ABGR8888` / `XBGR8888` 以及非 blob `ARGB8888` / `XRGB8888` 3D `ColorBuffer` 均走标准 NDK `R8G8B8A8_UNORM` AHB 直扫，2D Dumb 与硬解视频帧免 GPU 二次合成；同时透传 `FB_DAMAGE_CLIPS` 局部脏区与 `ASurfaceTransaction_setBufferDataSpace` 10-bit 色彩空间。
- **强制回落对照**：`adb shell setprop debug.asl.presenter egl` 可在 API 29+ 上强制走 Tier 2 做对比回归，置空恢复默认。
- **零空闲唤醒**：静态桌面在无新 KMS 提交时停止请求 `AChoreographer` 回调，空闲 200 ms 后将刷新率投票撤销回 `0.0`，回归无限 `ALooper_pollOnce(-1)` 阻塞。
- **多线程 ADPF 提示会话（API 33+）**：`asl-vsync` 经 `dlsym` 打开同进程多线程 `APerformanceHintSession`。窗口附着或 `KumquatServer` 客户端变化时，扫描 `/proc/self/task/*/comm` 将 `asl-vsync`、`gfxstream` `RenderThread*` 与 `asl-kq-*` 按 TID 升序去重纳入会话，上限 16 条线程。API 34+ 原地调用 `setThreads`，API 33 重建会话；API < 33 或无 HAL 支持时零 `/proc/self/task` 扫描。API 36+ 在空闲态收到 `InputHub` 输入时限频调用 `notifyWorkloadIncrease`，活跃期经原子快检保持零额外唤醒。

## 全链路显式同步（`sync_file` 与 `drm_syncobj`）

虚拟 KMS 扫描输出与 3D 渲染统一采用标准 Linux `sync_file` 与 `drm_syncobj` 显式同步：

1. **客户端渲染同步（原生 `sync_file` Out-Fence）**：
   - 宿主仅对跨进程或交换链所需的 GLES `EGL_SYNC_NATIVE_FENCE_ANDROID`（`eglDupNativeFenceFDANDROID`）与 Vulkan `VK_KHR_external_fence_fd`（`vkGetFenceFdKHR`），将真实内核 `sync_file` FD 登记到 `ExternalObjectManager`；上下文销毁时按 `ctxId` 自动回收未消费项。
   - 客体经 `GFXSTREAM_ACQUIRE_SYNC` + `kShareableOut` 直接导出为客体 `sync_file` 或 `drm_syncobj` 并本地 `poll(2)`，跳过 `SyncThread` 与 `eventfd` 桥接。
   - 纯进程内 `EGL_SYNC_FENCE_KHR` 保持走轻量 ASG 围栏路径，避免逐帧 `glFlush` 与 `SCM_RIGHTS` FD 传递。
2. **原子提交与 HWC 围栏直通**：
   - Sentry 将 `IN_FENCE_FD` 解析为宿主 `sync_file` 或 `eventfd`，随 `KMS_OP_ATOMIC_COMMIT` 经 `SCM_RIGHTS` 交给 `KmsServer`，并同步签发 `OUT_FENCE_PTR` 对应的 `sync_file` FD 返回客体。
   - 真实 `sync_file` 直接透传至 `ASurfaceTransaction_setBuffer` 由 HWC 硬件侧等待；非 `sync_file` 等待对象由 `KmsServer` 异步等待后再提交。
3. **VSYNC 流水线完成与释放反馈**：
   - API 31+ 上，`SurfaceControlPresenter` 在 `OnCommit` 回调触发时即回传 `FrameResult::Committed`，`KmsServer` 立刻向客体发出 `KMS_EVENT_FLIP_COMPLETE` 以推进下一帧（同步触发 `DRM_EVENT_FLIP_COMPLETE` 与 `OUT_FENCE_PTR`）。
   - 旧平面缓冲暂存于 `pending_release` 队列，待 `OnComplete` 携带真实硬件 `previousReleaseFenceFd` 到达后再释放引用；API 29–30 在 `OnComplete` 单阶段完成翻页与释放。
   - 附着窗口后的首帧锁存会置位 `DisplayState.firstFramePresented`，供前端无缝转场精确对齐撤罩时机。
4. **窗口分离回落**：
   - Android `DisplayScreen` 离开前台（`attached = false`）时，`KmsServer` 将离线配速降至 4 Hz（250 ms），避免后台桌面持续按 120 Hz 空转。
   - 重新附着时立即重置 `pace_timer`，零延迟唤醒并恢复画面。

## Kumquat 并发模型与统一 `virtio-gpu-asg` 共享环

每个客体 `/dev/dri/{card0,renderD128}` 渲染连接独占一条到宿主 `<dir>/gpu` 的 `AF_UNIX SOCK_SEQPACKET` 连接。GLES 与 Vulkan 共用同一套上游 `virtio-gpu-asg` 共享内存环，相关渲染期特性（硬件压缩纹理直通、按共享组隔离与资源释放）见[渲染栈](rendering.md)：

| 维度 | 实现与关键参数 |
| --- | --- |
| **Sentry 客户端** | `runtime/sentry/go/pkg/sentry/extensions/virtgpu/kumquat.go` 中的 `kumquatConn` 在 `drmFD.mu` 保护下复用固定 `recvBuf`、`oobBuf`、`submitBuf` 与 `fdsBuf`，消除热路径堆分配 |
| **宿主并发与导出** | `KumquatServer` 为每条连接派生工作线程 `asl-kq-<id>` 并复用栈缓冲；始终开启 `RENDERER_FLAG_USE_EXTERNAL_BLOB` 导出 ASG memfd；锁内仅校验归属并钉住 `Arc<MemoryMapping>`，锁外完成销毁与 `AHardwareBuffer_getNativeHandle` 主 DMA-BUF FD 提取 |
| **ASG 共享环与合批** | 写缓冲 **2 MiB**、`kAsgWriteStepSize` **256 KiB**、`maxOutstanding = 7`、宿主 `kStreamBufferSize` **288 KiB**、大包分块 **1 MiB**；客体经 `asg_context_attach` 只读附着，≤ 256 KiB 小包在 `writeFully` 自动合批，`eglDestroySyncKHR` 走异步 `rcDestroySyncKHRAsync` |
| **双向 Dekker 唤醒** | `GFXSTREAM_CONTEXT_CREATE` 经 `KUMQUAT_CMD_ASG_ATTACH_WAKE`（`0x405`）绑定持久 `eventfd` 并复用 `asg_guest_state`；客体 500 µs 自旋后经 `VIRTGPU_WAIT_ASG_EVENT`（`0x02`）等待，宿主 200 µs 自旋、唤醒后单次延展至 600 µs，零 `sched_yield` 并感知客体退出 |

## 关键架构边界与决策依据

### 为什么由客体独占虚拟 DRM/KMS 而非在宿主实现 Wayland 合成器

移动端与桌面场景绝大多数时间都是全屏使用单一 Linux 桌面环境。把 Wayland 合成器放在 Android 宿主侧需要长期维护数十项 Wayland 协议、窗口管理器与标题栏，却仍无法直接运行 Phosh、Plasma Mobile 或 GNOME Shell 这类完整原生桌面，嵌套运行还会引入双层合成与双倍 IPC。采用独占虚拟 DRM/KMS 边界带来三项收益：

1. **极简稳定的宿主边界**：宿主专注维护虚拟硬件与跨进程原语（`KmsServer`、`InputHub`、`AgentBridge`、`KumquatServer`、`ImportedAhbStore`），不承担 Wayland 合成、窗口管理或标题栏渲染；硬件视频编解码与摄像头采集各自独立为按需单例角色。
2. **原生桌面零修改直出**：未修改的原生 Linux 桌面合成器以 DRM Master 身份驱动 4 平面硬件 Overlay，命中 `ASurfaceControl` Tier 1 HWC `DEVICE` 直扫，并完整保留各自的移动手势、通知栏、应用启动器、窗口管理与原生 Xwayland 能力。
3. **标准协议桥接宿主能力**：中文/Emoji 输入法、软键盘光标追踪与遮挡同步、双向剪贴板、输出管理与软键盘开关均经标准客体协议（`zwp_input_method_v2` / `v1`、`IBus`、`XIM`、`ext_data_control_v1` / `zwlr_data_control_v1`、`zwlr_output_manager_v1`、`sm.puri.OSK0`）由单一 `asl-guest-agent` 接入，无需桌面源码补丁。`AgentBridge` 协议同时预留 `IdleInhibit` → `KEEP_SCREEN_ON` 链路，当前 `asl-guest-agent` 暂未主动上报。

### 为什么不支持 Vulkan 1.0

宿主硬件 Vulkan 探测要求物理设备为硬件 GPU、API ≥ **1.1** 且具备 Android AHB 零拷贝扩展，明确拒绝 Vulkan 1.0 与 SwiftShader/Lavapipe 等软件驱动（完整准入条件见[硬件 Vulkan 与 WSI](rendering.md#硬件-vulkan-与-wsi)）。仅支持 Vulkan 1.0 或无硬件 Vulkan 的设备不下发 `CAPSET_GFXSTREAM_VULKAN` 与 `VK_DRIVER_FILES`，容器自动运行硬件 GLES 3.2 与 MobileGlues 桌面 GL 4.0。

### 为什么 GLES 与 Vulkan 统一使用上游 `virtio-gpu-asg`

客体 `HostConnection` 统一使用上游 `virtio-gpu-asg` 共享内存环：GLES 走 `kCapsetGfxStreamGles`，Vulkan 走 `kCapsetGfxStreamVulkan`。配合双向对称 Dekker `eventfd` 唤醒、只读附着、退出通知与 2 MiB 合批，两条渲染管线共享同一套高吞吐、低延迟且零 `sched_yield` 忙等的传输环，无需为 GLES 额外维护私有上传路径。

### 为什么全屏 3D 不强行切换 `DRM_FORMAT_MOD_LINEAR` 走合成器 KMS Direct Scanout

虚拟 KMS 平面按 Linux DRM 规范在 `IN_FORMATS` 中仅声明 `DRM_FORMAT_MOD_LINEAR`，而 `libasl.graphics.egl.so` 导出的 3D `ColorBuffer` 保持 `DRM_FORMAT_MOD_INVALID` 以保留宿主 GPU（如 Adreno UBWC）硬件帧缓冲压缩。若通过 `zwp_linux_dmabuf_v4` scanout tranche 强迫全屏 3D 应用分配 `DRM_FORMAT_MOD_LINEAR`（`VIRGL_BIND_LINEAR`），会直接关闭 3D 渲染目标自身的硬件带宽压缩。因此保持 `MOD_INVALID` 经客体合成器零拷贝纹理采样输出至主平面，再由宿主 `SurfaceControlPresenter` 命中 Tier 1 HWC `DEVICE` 直扫。

## 容器接入与命名边界

容器开启 `--label dev.asl.graphics=true` 启动后，引擎按 `SHA-256(containerId)` 前 16 位十六进制确定性派生宿主目录 `<dataDir>/run/graphics/<hex16>`，并拉起按 `graphics:<containerId>` 命名的独立 `GraphicsService` Employee。如需切换或指定容器的宿主 Vulkan 驱动（默认 `system`、内置开源驱动 `builtin:{turnip,panvk,panvk-bifrost,radv-xclipse}`、导入驱动 `custom:<hex16>` 或宿主 `.so` 绝对路径），可附加 `--label dev.asl.graphics.vulkan-driver=<取值>`，详见[硬件 Vulkan 与 WSI](rendering.md#硬件-vulkan-与-wsi)。

| 宿主机/Android 侧 | 容器内（统一 `asl` / `ASL` 命名） | 用途 |
| --- | --- | --- |
| `<dir>/gpu` + `<dir>/kms` | `/dev/dri/card0`（`226:0`）、`/dev/dri/renderD128`（`226:128`） | Sentry `virtgpu` 连接宿主 `KumquatServer` 与 `KmsServer` |
| `<dir>/input` | `/dev/input/event0..3`（`13:64..67`） | Sentry `vinput` 连接宿主 `InputHub`（触控、键盘、相对鼠标、绝对指点） |
| `<dataDir>/run/codec/video` | `/dev/video32`（`81:32`）、`/dev/video33`（`81:33`） | Sentry V4L2 M2M 连接单例 `CodecService`（`dev.asl.codec=true` 或随显示自动联动） |
| `<dataDir>/run/camera/camera` | `/dev/video0..N`（`81:0..N`） | Sentry V4L2 Capture 连接单例 `CameraService`（`dev.asl.camera=true`） |
| `<dir>/s/`（只读 bind） | `/mnt/asl/run/graphics/{agent,host.env}` | 客体 `asl-guest-agent` 连接 `AgentBridge`（P2P D-Bus `dev.asl.GraphicsAgent1`），并读取宿主时区 `ASL_HOST_TZ` |
| 容器可写 `tmpfs`（`0700`） | `/mnt/asl/run/xdg` | 默认 `XDG_RUNTIME_DIR`，供客体桌面合成器自主监听 `wayland-0` |
| Sentry 内部只读 `tmpfs` | `/run/udev/{control,data/c*}` | 挂载在 `spec.Mounts` 之后，提供静态设备库与 `udev_available()` 标记，不被 `--tmpfs /run` 遮蔽 |
| `lib/arm64-v8a/libasl.erofs.features.{graphics,codec}.so` | `/mnt/asl/opt/{graphics,codec}/` | 上游 `fsimpl/erofs` 按能力懒挂（16 KiB 页对齐直映，零 AppFuse）；承载客体图形库、ICD、`asl-guest-agent` 与独立 VA-API 驱动 `/mnt/asl/opt/codec/lib/dri/libasl.codec.vaapi.so` 及 `asl_drv_video.so` 软链 |

引擎与 Sentry 按宿主 Kumquat `QUERY_HOST_CAPS` 与 `CodecService` 探测能力为初始进程与 `docker exec` 自动注入环境变量，显式 `-e` 优先：

- **始终注入（显示容器）**：`XDG_RUNTIME_DIR=/mnt/asl/run/xdg`、`GFXSTREAM_TESTDATA_PATH=/mnt/asl/opt/graphics/lib/private`，并在 `LD_LIBRARY_PATH` 追加 `/mnt/asl/opt/graphics/lib`。`WAYLAND_DISPLAY` 与 `MG_DIR_PATH` 由客体会话脚本（如 `asl-desktop-session`）按需设置，不由 Engine 或 Sentry 预注入。
- **按能力位条件注入**：`HOST_CAP_VULKAN` 注入 `VK_DRIVER_FILES`；仅当显式设置 `ASL_GL_BACKEND=zink` 且宿主置位 `HOST_CAP_ZINK` 时注入 Zink 覆盖，不满足直接报错；当且仅当 `virtgpu` 与 `CodecService` 均就绪时注入 `LIBVA_DRIVER_NAME=asl` 与 `LIBVA_DRIVERS_PATH=/mnt/asl/opt/codec/lib/dri`。
- **隔离保证**：未声明对应 `dev.asl.{graphics,codec,camera}` 标签的容器不暴露相应设备节点或环境变量。

## 前台显示客户端层与服务端分工

> [!NOTE]
> 图形域前后端整体归属可选 **`split_graphics`** Split APK（含 `app/graphics`、`runtime/graphics/{kotlin,rust}/{client,server}`、`runtime/graphics/assets`、`contracts/parcel/graphics`、`libasl.graphics.client.so`、`lib/arm64-v8a/libasl.erofs.features.graphics.so` 以及按需解压的 `assets/graphics/vulkan/{turnip,panvk,radv}.tar.zst`）。
> 它经 `GraphicsDriver`、`DisplayActivityOverride`、`DisplayGrpcServiceContributor` 与 `ZstdBundle`（`TurnipZstdBundle`、`PanvkZstdBundle`、`RadvZstdBundle`）接入 `base`；未安装时请求 `dev.asl.graphics=true` 或打开显示器抛出 `FeatureNotInstalledException`，`DisplayBridgeService` 返回 gRPC `UNIMPLEMENTED`。各 `uniffi_android_library` 仅同域可见。

| 层次与模块 | 运行进程 | 职责与公开契约 |
| --- | --- | --- |
| **服务端**（`runtime/graphics/{kotlin,rust}/server`） | `graphics:<containerId>` Employee | 注册 `GraphicsService`、`GraphicsDriver` SPI 与 `GraphicsControl`；承载 `KmsServer`、`InputHub`、`AgentBridge`、Kumquat GPU、`ImportedAhbStore` 与 `VsyncPresenter`（`libasl.graphics.so`、`libgfxstream_backend.so`） |
| **前台客户端层**（`runtime/graphics/{kotlin,rust}/client`） | 调用方前台进程（`:main`） | 消费 `libasl.graphics.client.so`（Jetpack `GameActivity` 4.4.2 + Rust `ALooper` 引擎），对外暴露 `DisplayActivity` 与 `DisplayClient`（含直出 UniFFI `DisplayInputClient`），一站式闭环 `SupervisorClient` 发现、Surface 代次附着、输入通道、视口缩放、1.0× 软键盘光标抬升、震动与屏幕常亮 |
| **旗舰 App 界面**（`app/graphics` 与 `app/webui`） | `:main` / `:webui` | `app/graphics` 经 `DisplayActivityOverride` 接管入口承载全屏显示、转场遮罩与悬浮 HUD，详见[应用界面与启动管线](../../architecture/app-ui.md)；`app/webui` 仅在本地环境展示能力开关与实时 `kmsActive` 状态 |

关联的硬件编解码与摄像头运行在独立 `split_codec` / `split_camera` 单例 Employee（`CodecService` / `CameraService`，空闲 60 s 自动退出），经 `framework/media` 的 `AhbPoolSender` / `AhbPoolReceiver` 与 `GraphicsService` 零拷贝交换 AHB，详见[硬件视频编解码](../media/codec.md)与[摄像头子系统](../media/camera.md)。
