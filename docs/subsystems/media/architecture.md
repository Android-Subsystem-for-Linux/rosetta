# 图形与媒体架构

[文档目录](../../README.md) · [原生桌面与输入法接入](wayland.md) · [渲染栈](rendering.md) · [硬件视频解码](video.md) · [音频子系统](audio.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

**宿主 `DisplayTrade` 在按容器派生的独立 Android Employee 进程内，集中提供独占虚拟 DRM/KMS 服务（`KmsServer`）、4 节点标准 Linux `evdev` 输入集线器（`InputHub`）、客体会话代理桥（`AgentBridge`）、多线程 Kumquat GPU 服务、硬件视频解码服务和原生分层呈现管线。** 宿主不运行 Wayland 合成器或窗口管理器：容器内的未修改原生桌面合成器（Phosh / `phoc`、Plasma Mobile / `kwin_wayland`、GNOME Shell / `mutter`、`kmscube` 等）直接以 DRM Master 身份独占 `/dev/dri/card0` 渲染并原子提交到整块屏幕，零拷贝扫描输出至 Android `ASurfaceControl`（Tier 1 默认主路径）或降级 `NativeEglPresenter`（Tier 2）。

容器声明 `--label dev.asl.display=true` 后，通过标准 Linux 内核设备与协议（`/dev/dri/card0` Atomic KMS、`/dev/dri/renderD128`、`DMA-BUF`、`sync_file` / `drm_syncobj`、`/dev/input/event0..3`、`NETLINK_KOBJECT_UEVENT` + `/sys/class/{drm,input}` + `/run/udev/`、EGL/GBM/GLES、桌面 OpenGL、Vulkan、V4L2 M2M 与 VA-API）驱动宿主硬件，不引入私有显示协议或软件渲染回退。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器（/mnt/asl/）"]
        Comp["未修改原生桌面合成器<br/>Phosh（phoc）· Plasma Mobile（KWin 6）· GNOME Shell（Mutter）<br/>+ 原生 Xwayland"]
        Agent["asl-guest-agent（纯 Rust）<br/>login1 · IM v2/v1 · IBus · XIM · 剪贴板"]
        GLVK["libasl-{egl,gbm,gles}.so（Zink / MobileGlues）<br/>libasl-vulkan.so（Mesa gfxstream ICD）· asl_drv_video.so"]
        Comp --> GLVK
        Comp <-->|"Wayland / D-Bus / XIM"| Agent
    end
    subgraph Sentry["2. gVisor Sentry（runtime/core/sentry）"]
        KMSDev["/dev/dri/card0（226:0）· renderD128（226:128）<br/>4 平面 Atomic KMS · EDID · sync_file · uevent"]
        Evdev["/dev/input/event0..3（13:64..67）<br/>触控 · 键盘 · 相对鼠标 · 绝对指点"]
        V4L2["/dev/video0（81:0）<br/>V4L2 M2M 硬件解码"]
    end
    Comp --> KMSDev & Evdev
    GLVK --> KMSDev & V4L2
    subgraph Host["3. Android DisplayTrade（runtime/display）"]
        KMSSrv["KmsServer（<dir>/kms）<br/>4 平面提交 · 3 槽 Dumb AHB · 热插拔"]
        InHub["InputHub（<dir>/input）<br/>evdev 事件路由"]
        AB["AgentBridge（<dir>/s/agent）<br/>agent.proto（IME · 剪贴板 · 防休眠）"]
        KQ["多线程 KumquatServer + 无头 libgfxstream_backend.so<br/>GLES / Vulkan 统一 virtio-gpu-asg 共享环"]
        VS["VideoServer + MediaCodec + AImageReader"]
        REG["SyncobjRegistry · VideoFrameStore"]
        PRES["VsyncPresenter（AChoreographer）<br/>Tier 1: ASurfaceControl · Tier 2: NativeEglPresenter"]
        KQ & VS --> REG
        KMSSrv <--> REG
        KMSSrv --> PRES
    end
    KMSDev --> KMSSrv & KQ
    Evdev --> InHub
    Agent -->|"agent.proto"| AB
    V4L2 --> VS
    PRES --> Surface["DisplayScreen / SurfaceFlinger HWC"]
```

图形、显示与媒体专题按职责分为五篇：

- 本文：**端到端独占虚拟 KMS 架构、分层呈现、显式同步、传输与版本边界、容器接入**
- [原生桌面、输入法与剪贴板接入](wayland.md)：虚拟 DRM/KMS + `evdev`/`udev` 热插拔、`asl-guest-agent` 与三大原生桌面（Phosh、Plasma Mobile、GNOME Shell）及 Xwayland 接入
- [渲染栈（Vulkan / Zink / MobileGlues / EGL / Box64）](rendering.md)：Vulkan 1.1–1.4 能力探测、桌面 GL 双路径、EGL/GBM/GLES 与 x86_64 隔离
- [硬件视频解码（V4L2 M2M / VA-API）](video.md)：MediaCodec 异步管线、AImageReader 零拷贝、`/dev/video0` 与 `asl_drv_video.so`
- [音频子系统（PulseAudio + Oboe）](audio.md)：全局常驻 `AudioTrade`、嵌入式 PulseAudio 17.0、AAudio Fast Track、自适应水线与 AudioFocus
- 真机测量结果见[图形与桌面渲染实测](../../results/graphics-and-desktop.md)与[音频实测](../../results/audio.md)。

## 宿主无头渲染与按 API 分层呈现

`libgfxstream_backend.so` 不持有宿主 `ANativeWindow`、不创建窗口 `EGLSurface`，也不运行上游 AEMU `CompositorGl` 或 `FrameBuffer::post()`。它只执行客体 GLES/Vulkan 渲染命令并将 3D `ColorBuffer` 导出为带 `AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY` 标志的 `AHardwareBuffer`；屏幕呈现与窗口附着/分离由 `runtime/display/native/src/vsync.rs` 独占线程（`asl-vsync`，基于 `ALooper` + `AChoreographer`）按 Android API 级别分层驱动：

| 呈现层级 | 适用范围 | 合成与扫描输出机制 | 同步与释放语义 |
| --- | --- | --- | --- |
| **Tier 1：`SurfaceControlPresenter`** | 默认主路径（Android 10 / API 29+ 全系直连） | `ASurfaceControl` + `ASurfaceTransaction` 原子提交；虚拟 KMS 的 4 个 DRM 平面（`Primary` + 2×`Overlay` + `Cursor`）直接映射 HWC `DEVICE` 硬件 Overlay（`ABGR8888`/`XBGR8888` 与非 blob `ARGB8888`/`XRGB8888` 3D `ColorBuffer` 均以标准 NDK `R8G8B8A8_UNORM` AHB 直扫，2D Dumb 与硬件解码视频帧同样免 GPU 二次合成；保留对非 NDK format `5` 的安全底线拦截），透传 `FB_DAMAGE_CLIPS` 局部脏区（`ASurfaceTransaction_setDamageRegion`）、HDR10 静态元数据，并经 API 30+/31+ `ASurfaceTransaction_setFrameRateWithChangeStrategy` 在活跃期投票目标刷新率、空闲 200 ms 后撤销回 `0.0` | `ASurfaceTransaction_setBuffer` 透传内核 `sync_file` acquire fence；API 31+ 通过 `ASurfaceTransaction_setOnCommit` 在事务提交锁存后立即发出 `KMS_EVENT_FLIP_COMPLETE`（实现单 VSYNC 流水线化），同时将旧缓冲保留至 `OnComplete` 返回真实 `latchTime` 与硬件 `previousReleaseFenceFd` 再释放；API 29–30 在 `OnComplete` 完成翻页与释放 |
| **Tier 2：`NativeEglPresenter`** | 超硬件 Overlay 能力、非 SurfaceFlinger 窗口（如 `SurfaceTexture`）或 `debug.asl.presenter=egl` 时降级 | 独立 `EGLContext` 单 Pass `samplerExternalOES` 硬件合成（`eglSwapBuffersWithDamageKHR`） | `EGL_ANDROID_native_fence_sync` GPU 侧等待 acquire fence 并导出绘制完成 release `sync_file` |

可通过系统属性 `debug.asl.presenter=egl` 在 API 29+ 设备上强制回落到 Tier 2 做对比回归。静态桌面在无新 KMS 提交时自动停止请求 `AChoreographer` 回调并在 200 ms 冷却后撤销刷新率投票，回归无限 `ALooper_pollOnce(-1)` 阻塞保持零空闲唤醒；在支持 PowerHAL 提示会话的 API 33+ 设备上，`asl-vsync` 经 `dlsym` 打开同进程多线程 `APerformanceHintSession`，在窗口附着及 `KumquatServer` 客户端连接或 GPU 上下文建删时事件驱动扫描 `/proc/self/task/*/comm`，将 `asl-vsync`、`gfxstream` `RenderThread*` 与 `asl-kq-*` 渲染线程一并纳入会话（按 TID 升序去重并上限封顶 16 条，API 34+ 原地调 `APerformanceHint_setThreads`，API 33 重建会话，API < 33 或无 HAL 支持时静默降级且零 `/proc/self/task` 扫描），并在 API 36+ 设备上于空闲态收到 `InputHub` 触控/键鼠/输入法事件时限频发出 `APerformanceHint_notifyWorkloadIncrease` 提示（活跃渲染期经原子状态快检零额外控制唤醒）。

## 全链路显式同步（`sync_file` 与 `drm_syncobj`）

虚拟 KMS 扫描输出与 3D 渲染采用标准 Linux `sync_file` 与 `drm_syncobj` 显式同步：

1. **客户端渲染同步（原生 `sync_file` Out-Fence）**：宿主仅对跨进程/交换链所需的 GLES `EGL_SYNC_NATIVE_FENCE_ANDROID`（`eglDupNativeFenceFDANDROID`）与 Vulkan `VK_KHR_external_fence_fd`（`vkGetFenceFdKHR`）将真实内核 `sync_file` FD 登记到 `ExternalObjectManager`（上下文销毁时按 `ctxId` 自动回收未消费项），客体经 `GFXSTREAM_ACQUIRE_SYNC` + `kShareableOut` 直接导出为客体 `sync_file` 或 `drm_syncobj` 并本地 `poll(2)`（跳过 `SyncThread` + `eventfd` 桥接）；纯进程内 `EGL_SYNC_FENCE_KHR` 保持走轻量 ASG 围栏路径（免逐帧 `glFlush` 与 `SCM_RIGHTS` FD 传递）；
2. **原子提交与 HWC 围栏直通**：Sentry 将 `IN_FENCE_FD` 解析为宿主 `sync_file` 或 `eventfd` 随 `KMS_OP_ATOMIC_COMMIT`（`SCM_RIGHTS`）交给 `KmsServer`，并同步签发 `OUT_FENCE_PTR` 对应的 `sync_file` FD 返回客体；真实 `sync_file` 直接透传至 `ASurfaceTransaction_setBuffer` 在 HWC 硬件侧等待，非 `sync_file` 等待对象由 `KmsServer` 异步等待后提交；
3. **VSYNC 流水线完成与释放反馈**：API 31+ 上，`SurfaceControlPresenter` 在 `ASurfaceTransaction_setOnCommit` 触发即回传 `FrameResult::Committed`，`KmsServer` 立刻向客体发出 `KMS_EVENT_FLIP_COMPLETE`（触发 `DRM_EVENT_FLIP_COMPLETE` 与 `OUT_FENCE_PTR`）并将旧平面缓冲记入 `pending_release` 队列，待 `OnComplete` 回调携带真实硬件 `previousReleaseFenceFd` 到达后再释放引用，使客体合成器能在单个 VSYNC 周期内持续推进下一帧（API 29–30 回退至 `OnComplete` 单阶段完成）；附着窗口后的首帧锁存还会置位 `DisplayState.firstFramePresented`，供前端无缝转场精确对齐撤罩时机；
4. **窗口分离回落**：当 Android `DisplayScreen` 离开前台（`attached=false`）时，`KmsServer` 将离线配速降至 4 Hz（`250 ms`）防止后台桌面持续按 120 Hz 空转；重新附着时立即重置 `pace_timer` 零延迟唤醒恢复画面。

## Kumquat 并发模型与统一 `virtio-gpu-asg` 共享环

每个客体 `/dev/dri/{card0,renderD128}` 渲染连接独占一条到宿主 `<dir>/gpu` 的 `AF_UNIX SOCK_SEQPACKET` 连接：

- **Sentry 侧（`runtime/core/sentry/pkg/sentry/extensions/virtgpu/kumquat.go`）**：`kumquatConn` 在 `drmFD.mu` 保护下复用固定 `recvBuf`、`oobBuf`、`submitBuf` 与 `fdsBuf`，消除热路径堆分配；
- **宿主侧（`runtime/display/native/src/{kumquat.rs,kumquat_client.rs,stream_renderer.rs}`）**：`KumquatServer` 为每个客户端连接派生独立工作线程（`asl-kq-<id>`），每线程复用栈上 `read_buf` 与 `cmd_buf`，无条件启用 `RENDERER_FLAG_USE_EXTERNAL_BLOB` 使无硬件 Vulkan 设备也可通过 `RingBlob::CreateWithShmem` 导出 ASG memfd；`VirtioGpuFrontend` 使用 `mStateMutex` 保护资源/上下文表并在锁外执行销毁；Rust `Kumquat` 仅在短暂持锁内校验资源归属并克隆 `Arc<MemoryMapping>` 钉住页映射，随即在锁外执行资源回收与经 `libnativewindow.so` `AHardwareBuffer_getNativeHandle` 配合 `/proc/self/fd` 与 `lseek` 直接提取主 DMA-BUF FD 的导出逻辑；
- **统一 `virtio-gpu-asg` 共享环传输与零拷贝 3D 资源**：GLES 与 Vulkan 均使用上游 `virtio-gpu-asg` 共享内存环（写缓冲 **2 MiB**、`kAsgWriteStepSize` **256 KiB**、`maxOutstanding = 7`，宿主 `kStreamBufferSize` **288 KiB**，大包分块 `1 MiB`），消除逐命令 `virtio-gpu-pipe` ioctl 往返与冗余 `GLProcessPipe`；客体 `AddressSpaceStream` 以 `asg_context_attach` 只读附着避免覆写运行中宿主环头，`writeFully` 小包（≤ 256 KiB）留在流本地缓冲随指令流自然合批（`writeFullyAsync` 保持及时冲刷），客体 `eglDestroySyncKHR` 无条件走异步 `rcDestroySyncKHRAsync`；宿客体全路径采用**双向对称 Dekker `SEQ_CST` + 持久 `eventfd` 阻塞唤醒**（`GFXSTREAM_CONTEXT_CREATE` 时经 `KUMQUAT_CMD_ASG_ATTACH_WAKE` `0x405` 绑定持久宿主 `eventfd` 并复用 `from_host_large_xfer.ring->state` 作为 `asg_guest_state`；客体 500 µs 纯用户态自旋后经 `DRM_IOCTL_VIRTGPU_WAIT` `VIRTGPU_WAIT_ASG_EVENT` `0x02` 阻塞等待宿主事件通知、不再触发 gVisor `usleep(50)` 休眠悬崖，且 `maybeNotifyHost` 先只读核对再原子 CAS `NEED_NOTIFY → CAN_CONSUME` 避免重入 ping 风暴；宿主 200 µs 自旋、唤醒休眠客体后单次延展至 600 µs 避免宿客体双睡乒乓，全路径零 `sched_yield`）与退出信号感知（防客体 `SIGKILL` 宿主挂死），配合宿主 `NativeTextureDecompression = true`（硬件 ETC2/ASTC 压缩纹理直通）、单线程 `GLSharedGroup` 异步 `glBufferData`、256 KiB 跨行纹理打包与 `AsyncUnmapBufferEnabled`（`glUnmapBuffer` / `glFlushMappedBufferRange`）；3D `RESOURCE_CREATE_3D` 对非 `VIRGL_BIND_LINEAR` 的纯 GPU 渲染目标采用惰性线性暂存分配（零匿名页开销），并在 `GLEScontext` 析构时释放内部 `m_blitState.eglImageTex` / `resolveFbo`，确保 GLES Wayland 应用反复启停时宿主 `EGL mtrack` 零泄漏。

## 关键架构边界与决策依据

### 为什么由客体独占虚拟 DRM/KMS 而非在宿主实现 Wayland 合成器

移动端与桌面场景绝大多数时间都是全屏使用单一 Linux 桌面环境。把 Wayland 合成器放在 Android 宿主侧需要长期维护数十项 Wayland 协议、浮动/平铺窗口管理器与标题栏，却仍无法直接运行 Phosh、Plasma Mobile 或 GNOME Shell 这类完整原生桌面（嵌套运行反而引入双层合成与双倍 IPC）。切换到独占虚拟 DRM/KMS 后：

1. 宿主彻底删去 Smithay、libxkbcommon、SSD 标题栏与 `xwayland-satellite`，聚焦于极简稳定的虚拟硬件边界（`KmsServer`、`InputHub`、`AgentBridge`、`KumquatServer`、`VideoServer`）；
2. 未修改的原生 Linux 桌面合成器直接以 DRM Master 身份驱动 4 平面硬件 Overlay（`ASurfaceControl` Tier 1 零拷贝 HWC `DEVICE` 直出），并自动获得其完整的移动触控手势、通知栏、应用启动器、窗口管理与原生 Xwayland 能力；
3. 宿主 Android 原生能力（中文/Emoji 输入法、双向剪贴板、防休眠与软键盘切换）统一通过标准客体侧协议（`zwp_input_method_v2` / `v1`、`IBus`、`XIM`、`ext_data_control_v1` / `zwlr_data_control_v1`、`sm.puri.OSK0`）由单一 `asl-guest-agent` 零轮询接入，无任何桌面补丁。

### 为什么不支持 Vulkan 1.0

宿主硬件 Vulkan 探测强制要求物理设备同时满足 `INTEGRATED_GPU`/`DISCRETE_GPU`、API ≥ **1.1**、存在图形队列，且支持 `VK_ANDROID_external_memory_android_hardware_buffer` 及其前置扩展（`VK_KHR_dedicated_allocation`、`VK_KHR_get_memory_requirements2`、`VK_KHR_external_memory`、`VK_EXT_queue_family_foreign`），明确拒绝 Vulkan 1.0 与 SwiftShader/Lavapipe 等软件驱动。在仅支持 Vulkan 1.0 或无硬件 Vulkan 的设备上，宿主不下发 `CAPSET_GFXSTREAM_VULKAN` 与 `VK_DRIVER_FILES`，容器自动运行硬件 GLES 3.2 与 MobileGlues 桌面 GL 4.0。

### 为什么 GLES 与 Vulkan 统一使用上游 `virtio-gpu-asg`

客体默认不注入 `GFXSTREAM_TRANSPORT`，由 `HostConnection` 统一使用上游 `virtio-gpu-asg`（GLES 走 `kCapsetGfxStreamGles`，Vulkan 走 `kCapsetGfxStreamVulkan`），不再维护私有 32 MiB 共享纹理上传环与 `PipeWriteCoalescer`。上游原本在 GLES 禁用 ASG 源于 50M 次 `sched_yield()` 忙等导致音频线程饥饿与缺少维护；通过在宿客体两侧补齐双向对称 Dekker `SEQ_CST` + 持久 `eventfd` 唤醒（客体 500 µs 自旋 + `VIRTGPU_WAIT_ASG_EVENT`、宿主 200/600 µs 自旋 + `eventfd`）、CAS 通知去重、只读附着初始化、客体强杀退出通知与 2 MiB / 256 KiB Type-1 异步合批快径，GLES 与 Vulkan 共享同一套高吞吐、低延迟、零死锁的共享环传输。

### 为什么全屏 3D 不强行切换 `DRM_FORMAT_MOD_LINEAR` 走合成器 KMS Direct Scanout

虚拟 KMS 平面按 Linux DRM 规范在 `IN_FORMATS` 中仅声明 `DRM_FORMAT_MOD_LINEAR`，而 `libasl-egl.so` 导出的 3D `ColorBuffer` 保持 `DRM_FORMAT_MOD_INVALID` 以保留宿主 GPU（如 Adreno UBWC）硬件帧缓冲压缩。若通过 `zwp_linux_dmabuf_v4` scanout tranche 强迫全屏 3D 应用分配 `DRM_FORMAT_MOD_LINEAR`（`VIRGL_BIND_LINEAR`），会直接关闭 3D 渲染目标自身的硬件带宽压缩；因此保持 `MOD_INVALID` 经客体合成器零拷贝纹理采样输出至主平面，并由宿主 `SurfaceControlPresenter` 命中 Tier 1 HWC `DEVICE` 直扫。

## 容器接入与命名边界

容器开启 `--label dev.asl.display=true` 启动后，引擎按 `SHA-256(containerId)` 前 16 位十六进制确定性派生宿主目录 `<filesDir>/d/<hex16>` 并派生按 `display:<containerId>` 命名的独立 `DisplayTrade` Employee（如需在单个容器内替换宿主 Vulkan 驱动，如加载开源 Mesa Turnip，可同时附加 `--label dev.asl.display.vulkan-driver=<宿主 .so 绝对路径>`，详见[渲染栈](rendering.md#硬件-vulkan-与-wsi)）：

| 宿主机/Android 侧 | 容器内（统一 `asl` / `ASL` 命名） | 用途 |
| --- | --- | --- |
| `<dir>/gpu` + `<dir>/kms` | `/dev/dri/card0`（`226:0`）与 `/dev/dri/renderD128`（`226:128`） | Sentry `virtgpu` 连接宿主 `KumquatServer` 与 `KmsServer` |
| `<dir>/input` | `/dev/input/event0..3`（`13:64..67`） | Sentry `vinput` 连接宿主 `InputHub`（触控、键盘、相对鼠标、绝对指点） |
| `<dir>/video` | `/dev/video0`（`81:0`，需宿主存在硬件解码器） | Sentry V4L2 M2M 连接宿主 `VideoServer` |
| `<dir>/s/`（只读 bind，覆盖预建空挂载点） | `/mnt/asl/run/display/{agent,safe-insets.env}` | 客体 `asl-guest-agent` 连接宿主 `AgentBridge`（`agent.proto`），以及宿主原子写入的挖孔/圆角物理安全区配置 |
| 容器可写 `tmpfs`（`0700`） | `/mnt/asl/run/xdg` | 默认 `XDG_RUNTIME_DIR`，供客体桌面合成器自主监听 `wayland-0` |
| Sentry 内部只读 `tmpfs`（挂在 `spec.Mounts` 之后） | `/run/udev/{control,data/c*}` | 静态设备数据库与 `udev_available()` 标记，不被 `--tmpfs /run` 遮蔽 |
| APK `assets/mnt.erofs` 内 `opt/graphics/`（上游 `fsimpl/erofs` 只读挂载） | `/mnt/asl/opt/graphics/` | 客体图形运行库、ICD、VA-API 驱动、`bin/asl-guest-agent`、`bin/asl-desktop-session`、KWin/IBus/GNOME Shell 扩展资产 |

引擎按宿主 Kumquat `QUERY_HOST_CAPS` 能力位为初始进程与 `docker exec` 自动注入环境变量（显式 `-e` 优先）：

- **始终注入**：`XDG_RUNTIME_DIR=/mnt/asl/run/xdg`、`GFXSTREAM_TESTDATA_PATH=/mnt/asl/opt/graphics/lib/private`、`MG_DIR_PATH=/mnt/asl/opt/graphics/share/mobileglues`，并在 `LD_LIBRARY_PATH` 追加 `/mnt/asl/opt/graphics/lib`（不再预注入 `WAYLAND_DISPLAY` 或 `GFXSTREAM_TRANSPORT`，GLES/Vulkan 统一默认走 `virtio-gpu-asg`）。
- **按能力位条件注入**：`HOST_CAP_VULKAN` 注入 `VK_DRIVER_FILES`；仅当容器显式设置 `ASL_GL_BACKEND=zink` 且宿主置位 `HOST_CAP_ZINK` 时注入 Zink 覆盖（不满足直接报错）；`HOST_CAP_VIDEO_DECODE` 注入 `LIBVA_DRIVER_NAME=asl` 与 `LIBVA_DRIVERS_PATH=/mnt/asl/opt/graphics/lib/dri`。
- **隔离保证**：未声明 `dev.asl.display=true` 的容器不暴露任何图形/输入/视频设备节点或环境变量。

Android 侧由 `runtime/display/android` 提供 `DisplayTrade`（含 `DisplayControl.openInputChannel()` 零拷贝输入套接字与 `updateSafeInsets()`）、`DisplayActivityBridge` 与 `DisplayClipboardSync`，由 `runtime/display/activity-native`（`libasl.display.activity.so`）基于 Jetpack `GameActivity` 4.4.2 与 `GameTextInput` 在纯 Rust `ALooper` 线程中直接消费原生触控/按键/输入法事件并经 `SOCK_SEQPACKET` 投递给 `InputHub` 与 `AgentBridge`，由 `app/` 的全屏 [DisplayScreen](../../../app/src/main/java/com/github/asl/rosetta/display/DisplayScreen.kt) 提供 1.0×–4.0× 视口缩放平移与远控悬浮条（进入全屏显示后自动暂停隐藏的 Dashboard `WebView` 渲染与定时器并在退出转场前同步恢复，消除后台 WebView CPU 占用，详见[应用界面与启动管线](../../architecture/app-ui.md)）；`3rdparty/arcane` 仅在本地环境（`isRosettaBridgeAvailable() && envId === '0'`）展示显示/音频开关与实时 `kmsActive` 状态。
