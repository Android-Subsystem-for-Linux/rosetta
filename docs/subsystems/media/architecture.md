# 图形与媒体架构

[文档目录](../../README.md) · [Wayland 与桌面](wayland.md) · [渲染栈](rendering.md) · [硬件视频解码](video.md) · [音频子系统](audio.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

**宿主 `DisplayRole` 在按容器派生的独立 Android Worker 进程内提供纯 Rust 标准 Wayland Server 与内置多窗口管理器（支持浮动/最大化/全屏/左右分屏平铺、纯 Rust SSD 标题栏与全屏遮挡剔除）、多线程 Kumquat GPU 服务、硬件视频解码服务与原生分层呈现管线；`libgfxstream_backend.so` 仅以无头渲染引擎运行，窗口生命周期与屏幕合成完全由 Android 原生 `ASurfaceControl`（Tier 1 默认主路径）及超层数/离屏降级 `NativeEglPresenter`（Tier 2）承担。** 容器声明 `--label dev.rosetta.display=true` 后，客体既可在不运行嵌套合成器的情况下直接组建多窗口桌面（`swaybg` + `waybar` + 原生 Wayland 应用 + `xwayland-satellite` 无根 X11 应用），也可通过标准 Linux 接口（Wayland、`DMA-BUF`、Linux DRM `drm_syncobj`、EGL/GBM/GLES、桌面 OpenGL、Vulkan、V4L2 M2M 与 VA-API）直接驱动宿主 GPU 与硬件视频解码器，不引入废弃协议或软件渲染回退。

```mermaid
flowchart LR
    subgraph Guest["Linux 容器（/mnt/asl/）"]
        App["2D/3D Wayland 应用 · waybar / swaybg<br/>xwayland-satellite（无根 X11）· 嵌套合成器（可选）<br/>Vulkan Compute · ffmpeg / mpv"]
        GLStack["libasl-{egl,gbm,gles}.so<br/>Mesa Zink GL 4.6 / MobileGlues GL 4.0"]
        VK["libasl-vulkan.so（Mesa gfxstream ICD）<br/>Wayland + X11/XCB DRI3 WSI"]
        VA["asl_drv_video.so（VA-API 后端）"]
        App --> GLStack
        App --> VK
        App --> VA
    end
    subgraph Sentry["gVisor Sentry（runtime/core/sentry）"]
        VirtGPU["/dev/dri/renderD128<br/>GEM / Blob / drm_syncobj / DMA-BUF"]
        V4L2["/dev/video0<br/>V4L2 M2M 状态解码器"]
        SCM["decorfs SCM_RIGHTS<br/>dmabuf · sync_file · memfd · pipe"]
        GLStack --> VirtGPU
        VK --> VirtGPU
        VA --> V4L2
        App -->|"AF_UNIX"| SCM
    end
    subgraph Host["Android DisplayRole（runtime/display）"]
        WL["纯 Rust Wayland Server + 窗口管理器（wayland-0）<br/>32 项协议 · 纯 Rust SSD 标题栏 · 全屏遮挡剔除<br/>calloop 异步 syncobj + 惰性 3 槽 2D AHB"]
        KQ["多线程 KumquatServer<br/>每客户端线程 · VirtioGpuFrontend 互斥保护"]
        GFX["无头 libgfxstream_backend.so<br/>导出 COMPOSER_OVERLAY AHB"]
        VS["VideoServer + MediaCodec + AImageReader<br/>VideoFrameStore 零拷贝 NV12/P010 AHB"]
        REG["GpuRegistry（(st_dev, st_ino) → cb_handle）<br/>SyncobjRegistry（timeline 同步）"]
        PRES["VsyncPresenter（AChoreographer）<br/>Tier 1: ASurfaceControl（默认主路径）<br/>Tier 2: NativeEglPresenter（超层/降级）"]
        VirtGPU --> KQ --> GFX
        V4L2 --> VS
        SCM --> WL
        KQ <--> REG
        VS --> REG
        WL <--> REG
        WL --> PRES
    end
    PRES --> Surface["DisplayActivity / ANativeWindow"]
```

图形、显示与媒体专题按职责分为五篇：

- 本文：**端到端显示架构、分层呈现、显式同步、传输与版本边界、容器接入**
- [Wayland 协议与桌面接入](wayland.md)：纯 Rust Wayland Server 32 项协议清单、内置浮动/平铺窗口管理器与 SSD 标题栏、`xwayland-satellite` 无根 X11、统一 HarmonyOS Sans 字体与嵌套合成器接入
- [渲染栈（Vulkan / Zink / MobileGlues / EGL / Box64）](rendering.md)：Vulkan 1.1–1.4 能力探测、桌面 GL 双路径、EGL/GBM/GLES 与 x86_64 隔离
- [硬件视频解码（V4L2 M2M / VA-API）](video.md)：MediaCodec 异步管线、AImageReader 零拷贝、`/dev/video0` 与 `asl_drv_video.so`
- [音频子系统（PulseAudio + Oboe）](audio.md)：全局常驻 `AudioRole`、嵌入式 PulseAudio 17.0、AAudio Fast Track、自适应水线与 AudioFocus
- 真机测量结果见[图形与桌面渲染实测](../../results/graphics-and-desktop.md)与[音频实测](../../results/audio.md)。

## 宿主无头渲染与按 API 分层呈现

`libgfxstream_backend.so` 不持有宿主 `ANativeWindow`、不创建窗口 `EGLSurface`，也不运行上游 AEMU `CompositorGl` 或 `FrameBuffer::post()`。它只执行客体 GLES/Vulkan 渲染命令并将 3D `ColorBuffer` 导出为带 `AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY` 标志的 `AHardwareBuffer`；屏幕呈现与窗口附着/分离由 `runtime/display/native/src/vsync.rs` 独占线程（`rosetta-vsync`，基于 `ALooper` + `AChoreographer`）按 Android API 级别分层驱动：

| 呈现层级 | 适用范围 | 合成与扫描输出机制 | 同步与释放语义 |
| --- | --- | --- | --- |
| **Tier 1：`SurfaceControlPresenter`** | 默认主路径（Android 10 / API 29+ 全系直连） | `ASurfaceControl` + `ASurfaceTransaction` 原子提交；最多 8 层直接映射 HWC `DEVICE` 硬件 Overlay（3D、2D `wl_shm` 与硬件解码视频帧均免 GPU 二次合成），并通过 `ASurfaceTransaction_setDamageRegion` 透传局部脏区、通过 `setHdrMetadata_smpte2086`/`cta861_3` 透传 HDR10 静态元数据 | `ASurfaceTransaction_setBuffer` 透传内核 `sync_file` acquire fence；`OnComplete` 回调返回真实 `latchTime` 与每层硬件 `previousReleaseFenceFd` |
| **Tier 2：`NativeEglPresenter`** | Tier 1 超过 8 层、API 29–30 非全屏纯色层、非 SurfaceFlinger 窗口（如 `SurfaceTexture`）或 `debug.rosetta.presenter=egl` 时降级 | 独立 `EGLContext` 单 Pass `samplerExternalOES` 硬件合成（`eglSwapBuffersWithDamageKHR`）；作为 Tier 1 降级时先合成到离屏环形 `AHardwareBuffer` 再提交 `ASurfaceTransaction` | `EGL_ANDROID_native_fence_sync` GPU 侧等待 acquire fence 并导出绘制完成 release `sync_file` |

可通过系统属性 `debug.rosetta.presenter=egl` 在 API 29+ 设备上强制回落到 Tier 2 做对比回归。静态桌面在无脏帧时自动停止请求 `AChoreographer` 回调，保持零空闲 VSYNC 唤醒。

## 全链路显式同步（`drm_syncobj`）

3D 帧与视频帧同步统一采用 Linux DRM timeline `drm_syncobj` 与 Wayland `wp_linux_drm_syncobj_v1`，不实现已废弃的 `zwp_linux_explicit_synchronization_v1`，客体 Vulkan WSI 亦移除 `wait_before_present` CPU 停顿：

1. 客体通过 `/dev/dri/renderD128` 创建/导出 `drm_syncobj`，Sentry 经 Kumquat 扩展操作码（`0x400..0x403`）在宿主 `SyncobjRegistry` 分配成对的载体 FD 与事件通知 FD，并在客体 `DRM_IOCTL_VIRTGPU_EXECBUFFER` 完成后异步物化对应 timeline 点；
2. 客体提交 `wl_surface.commit` 时附带 acquire/release `(timeline, point)`；Wayland Server 在 `calloop` 事件循环内按表面 FIFO 队列异步等待 acquire 点物化：若为真实内核 `sync_file` 则直接交由 `ASurfaceTransaction_setBuffer` 或 `eglWaitSyncKHR` 在硬件侧等待，否则由 `calloop` 一次性监听事件就绪；
3. 当帧被下一帧替换时，`SurfaceControlPresenter` 从 `OnComplete` 取回 `previousReleaseFenceFd`（或 `NativeEglPresenter` 导出绘制完成 `sync_file`），`calloop` 监听该硬件 fence 就绪后再通知客体 release timeline 点与 `wl_buffer.release`。对未送入 SurfaceFlinger 即被新帧覆盖丢弃（`Discarded`）的中间帧，被替换 3D 缓冲随 `Discarded` 立即释放；同时 `CompositorState::maybe_submit_scene` 将 SurfaceFlinger 在途未完成事务数上限约束在 2 帧（`submitted_count < 2`），配合客体 `libasl-egl` 惰性扩展至最多 6 槽的 Wayland 交换链，既覆盖 120 Hz 下 SurfaceFlinger 约 2 个 VSYNC 的 `OnComplete` 管线深度，又让 `immediate`/`mailbox` 模式彻底消除无谓阻塞。

## Kumquat 并发模型与零分配热路径

每个客体 `/dev/dri/renderD128` 文件描述符独占一条到宿主 `<dir>/gpu` 的 `AF_UNIX SOCK_SEQPACKET` 连接：

- **Sentry 侧（`runtime/core/sentry/pkg/sentry/extensions/virtgpu/kumquat.go`）**：`kumquatConn` 在 `drmFD.mu` 保护下串行使用，连接内复用固定 `recvBuf`、`oobBuf`、`submitBuf` 与 `fdsBuf`，消除热路径每次 `recv()` / `submit3D()` 的 4 KiB 堆分配；
- **宿主侧（`runtime/display/native/src/{kumquat.rs,kumquat_client.rs}`）**：`KumquatServer` 在 accept 循环中为每个客户端连接派生独立工作线程（`rosetta-kq-<id>`），每线程复用栈上 `read_buf` 与 `cmd_buf`（零 4 KiB 副本、零 `SUBMIT_3D` `Vec` 分配）。Socket 收发、线协议编解码、`QUERY_HOST_CAPS`、`SYNC_*` timeline 操作、memfd/mmap 建图、`GpuRegistry` 登记与事件信号均在无锁路径并发执行；仅对内部 map 无锁的 `VirtioGpuFrontend`（`libgfxstream_backend.so`）与跟踪资源表以 `Mutex<RendererState>` 互斥保护。停机时在持锁状态下对所有活跃客户端 FD 调用 `shutdown(SHUT_RDWR)` 并等待工作线程全部退出后再在原始初始化线程执行 `stream_renderer_teardown()`。

## 2D `wl_shm` 直写与惰性 3 槽缓冲加速

2D `wl_shm` 表面与默认光标脱离 gfxstream `ColorBuffer`，直接由 `Native2dStore`（`runtime/display/native/src/presenter/ahb_2d.rs`）分配原生 `AHardwareBuffer`：

- **格式探测与免 CPU 通道重排**：启动时首次探测 `HAL_PIXEL_FORMAT_BGRA_8888`（值 `5`，带 `CPU_WRITE_OFTEN | GPU_SAMPLED_IMAGE | COMPOSER_OVERLAY`）。硬件支持时（如高通 Adreno Android 14），Wayland `ARGB8888`/`XRGB8888` 直接按原始字节写入 BGRA AHB，`XRGB8888` 依靠 HWC `ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE` 与着色器 `uForceOpaque` 忽略 X 通道，实现**零 CPU 字节重排、零 CPU Alpha 改写与 Tier 1 HWC `DEVICE` 直出**；硬件不支持原生 BGRA AHB 时，Tier 2 通过片段着色器 `uSwizzleRb` 零 CPU 重排，Tier 1 通过单遍 ARM64 NEON `vqtbl1q_u8`（每指令 4 像素、64 字节展开）融合进写操作直写锁定 AHB。
- **零整帧中转直写**：带 `F_SEAL_SHRINK` 的 `wl_shm` 池直接从只读 `mmap` 单次拷贝/NEON 流写进 `AHardwareBuffer_lock` 地址；未加封 FD 在全宽连续步距免重排场景下单次 `pread` 直写锁定 AHB，其余场景以 64 KiB L2 驻留条带分块 `pread` 后只写输出到 AHB，避免读取 Android Write-Combining gralloc 内存并彻底消除 16 MiB 级中转 `Vec`。
- **每表面惰性 3 槽暂存**：`Persistent2dCb` 为每个 2D 表面默认分配 2 个 AHB 槽位（`slots: [u32; 3]`，第 3 槽按需惰性分配）并按槽记录累积脏区。提交前统一按完整在用集合（`displayed_cbs` 与全部 `in_flight` 帧）检查槽位占用：若当前前槽空闲则原地更新；若前槽正被扫描输出或在途，则优先切到另一空闲槽位；仅当 Tier 1 异步 `OnComplete` 令前两槽同时在用时才惰性分配第 3 槽，彻底消除双槽盲切引发的 `AHardwareBuffer_lock` 争用与撕裂风险，且低频/Tier 2 场景零额外内存。

## 关键架构边界与决策依据

### 为什么不支持 Vulkan 1.0

宿主硬件 Vulkan 探测强制要求物理设备同时满足 `INTEGRATED_GPU`/`DISCRETE_GPU`、API ≥ **1.1**、存在图形队列，且支持 `VK_ANDROID_external_memory_android_hardware_buffer` 及其前置扩展（`VK_KHR_dedicated_allocation`、`VK_KHR_get_memory_requirements2`、`VK_KHR_external_memory`、`VK_EXT_queue_family_foreign`），明确拒绝 Vulkan 1.0 与 SwiftShader/Lavapipe 等软件驱动：

1. Android 零拷贝共享核心扩展 `VK_ANDROID_external_memory_android_hardware_buffer` 在规范上依赖 Vulkan 1.1 核心特性（外部内存、`VkMemoryDedicatedRequirements`、YCbCr 转换）；Vulkan 1.0 驱动无法将客体 Vulkan 渲染目标零拷贝导入宿主 `AHardwareBuffer` / HWC Overlay；
2. 上游 `gfxstream` 宿客体 Vulkan 编码与外部同步路径同样以 Vulkan 1.1 为基线。

在仅支持 Vulkan 1.0 或无硬件 Vulkan 的设备上，宿主不下发 `CAPSET_GFXSTREAM_VULKAN` 与 `VK_DRIVER_FILES`，容器自动稳定运行硬件 GLES 3.2 与 MobileGlues 桌面 GL 4.0。

### 为什么 GLES 保留 `virtio-gpu-pipe` 而 Vulkan / Zink 使用 ASG

`GFXSTREAM_TRANSPORT` 在客体环境默认保持 `virtio-gpu-pipe`（用于客体 GLES / MobileGlues），而 Vulkan（及运行在 Vulkan 之上的 Mesa Zink）在 `libasl-vulkan.so` 内部直接使用 gfxstream Vulkan ASG（Address Space Graphics，共享内存环形缓冲区）通道。不把 GLES 切到上游 `virtio-gpu-asg` 的原因有三项上游实现约束：

1. **同步回读与上下文切换竞态**：上游 GLES ASG 环在多线程嵌套合成器（如 `labwc` 并发 GLES 客户端）执行同步 `glReadPixels`/`glFinish` 与频繁 `eglMakeCurrent` 时存在环形缓冲区消费者/生产者唤醒停顿问题；
2. **Android EGL-on-EGL 翻译器刷出顺序假设**：宿主 `libgfxstream_backend.so` 启用 `ANDROID_EGL_ON_EGL=1` 走原生 Android GLES 驱动，GLES ASG 批处理刷出边界在上游主要面向桌面宿主机测试，未覆盖非 KVM Android `SOCK_SEQPACKET` Kumquat 路径；
3. **收益边界明确**：现代高负载 3D 应用与支持 Zink 的设备的桌面 OpenGL 已直接走 Vulkan ASG 通道；保留 `virtio-gpu-pipe` 使 GLES 与 MobileGlues 在全量设备上保持确定性与零死锁，不以牺牲稳定性换取未验证的上游实验开关。

## 容器接入与命名边界

容器开启 `--label dev.rosetta.display=true` 启动后，引擎按 `SHA-256(containerId)` 前 16 位十六进制确定性派生宿主目录 `<filesDir>/d/<hex16>` 并派生按 `display:<containerId>` 命名的独立 `DisplayRole` Worker：

| 宿主机/Android 侧 | 容器内（统一 `asl` / `ASL` 命名） | 用途 |
| --- | --- | --- |
| `<dir>/gpu` | `/dev/dri/renderD128`（`226:128`） | Sentry `virtgpu` 连接宿主 `KumquatServer` |
| `<dir>/video` | `/dev/video0`（`81:0`，需宿主存在硬件解码器） | Sentry V4L2 M2M 连接宿主 `VideoServer` |
| `<dir>/s/`（只读 bind，覆盖预建空挂载点） | `/mnt/asl/run/wayland/wayland-0` | 宿主纯 Rust Wayland Server 监听目录 |
| 容器可写 `tmpfs`（`0700`，覆盖预建空挂载点） | `/mnt/asl/run/xdg`（预建 `wayland-0 -> ../wayland/wayland-0` 与 `flock` 锁定的 `wayland-0.lock`） | `XDG_RUNTIME_DIR`，确保嵌套合成器自动顺延到 `wayland-1` |
| APK `assets/mnt/opt/graphics/`（随 `assets/mnt/` 1:1 只读挂载） | `/mnt/asl/opt/graphics/` | 客体图形运行库、ICD、VA-API 驱动、无根 X11 桥 `bin/xwayland-satellite`、会话脚本 `bin/asl-desktop-session` 与单一来源 `share/fonts/harmonyos-sans/` 字体包（供 App Compose/WebUI、宿主 SSD 标题栏与客体桌面共享） |

引擎按宿主 Kumquat `QUERY_HOST_CAPS`（`0x404`/`0x3404`）能力位为初始进程与 `docker exec` 自动注入环境变量（显式 `-e` 优先）：始终注入 `WAYLAND_DISPLAY=wayland-0`、`XDG_RUNTIME_DIR=/mnt/asl/run/xdg`、`GFXSTREAM_TRANSPORT=virtio-gpu-pipe`、`GFXSTREAM_TESTDATA_PATH=/mnt/asl/opt/graphics/lib/private`、`MG_DIR_PATH=/mnt/asl/opt/graphics/share/mobileglues`、`LD_LIBRARY_PATH` 追加 `/mnt/asl/opt/graphics/lib`；按能力位条件注入 `VK_DRIVER_FILES`（`HOST_CAP_VULKAN`）、Zink 桌面 GL 覆盖（`HOST_CAP_ZINK`）与 `LIBVA_DRIVER_NAME=asl` / `LIBVA_DRIVERS_PATH=/mnt/asl/opt/graphics/lib/dri`（`HOST_CAP_VIDEO_DECODE`）。未声明 `dev.rosetta.display=true` 的容器完全隔离，不暴露任何图形/视频设备节点或环境变量。

Android 侧由 `runtime/display/android` 提供 `DisplayRole`、`DisplayInputBridge`、`DisplayInputConnection` 与 `DisplayClipboardSync`，由 `app/` 的全屏 [DisplayActivity](../../../app/src/main/java/com/github/rosetta/app/DisplayActivity.kt) 提供 1.0×–4.0× 视口缩放平移与远控套件（详见[应用界面与启动管线](../../architecture/app-ui.md)）；`3rdparty/arcane` 仅在本地环境（`isRosettaBridgeAvailable() && envId === '0'`）展示显示/音频开关与实时窗口状态。
