# 显示与图形总体架构

[文档目录](../../README.md) · [原生桌面与输入法接入](desktop.md) · [渲染栈](rendering.md) · [硬件视频编解码](../media/codec.md) · [摄像头](../media/camera.md) · [音频](../media/audio.md) · [真机性能](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/display/` · `app/display/` · `contracts/parcel/display/` · `contracts/abi/rust/kms/` · `contracts/abi/rust/input/` · `runtime/core/go/sentry/pkg/sentry/extensions/virtgpu/`

**宿主 `DisplayTrade` 在按容器派生的独立 Android Employee 进程内，专注提供独占虚拟 DRM/KMS 服务（`KmsServer`）、4 节点标准 Linux `evdev` 输入集线器（`InputHub`）、客体会话代理桥（`AgentBridge`）、多线程 Kumquat GPU 服务、跨进程外部 AHB 导入/导出（`ImportedAhbStore`）和原生分层呈现管线；硬件视频编解码与摄像头采集分别解耦至独立按需单例 `CodecTrade` 与 `CameraTrade`，通过持久池化 `AHardwareBuffer` 跨进程零拷贝互通。** 宿主不运行 Wayland 合成器或窗口管理器：容器内的未修改原生桌面合成器（Phosh / `phoc`、Plasma Mobile / `kwin_wayland`、GNOME Shell / `mutter`、`kmscube` 等）直接以 DRM Master 身份独占 `/dev/dri/card0` 渲染并原子提交到整块屏幕，零拷贝扫描输出至 Android `ASurfaceControl`（Tier 1 默认主路径）或降级 `NativeEglPresenter`（Tier 2）。

容器按需组合 `--label dev.asl.display=true`、`dev.asl.codec=true`、`dev.asl.camera=true` 与 `dev.asl.audio=true`，通过标准 Linux 内核设备与协议（`/dev/dri/card0` Atomic KMS、`/dev/dri/renderD128`、`DMA-BUF`、`sync_file` / `drm_syncobj`、`/dev/input/event0..3`、`NETLINK_KOBJECT_UEVENT` + `/sys/class/{drm,input,video4linux}` + `/run/udev/`、EGL/GBM/GLES、桌面 OpenGL、Vulkan、V4L2 Capture/M2M 与 VA-API）驱动宿主硬件，不引入私有显示协议或软件渲染回退。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器（/mnt/asl/）"]
        Comp["未修改原生桌面合成器<br/>Phosh（phoc）· Plasma Mobile（KWin 6）· GNOME Shell（Mutter）<br/>+ 原生 Xwayland"]
        Agent["asl-guest-agent（纯 Rust）<br/>login1 · IM v2/v1 · IBus · XIM · 剪贴板"]
        GLVK["libasl.graphics.{egl,gbm}.so · libGLESv2_emulation.so<br/>libmobileglues.so / Zink · libasl.graphics.vulkan.so · libasl.codec.vaapi.so"]
        Comp --> GLVK
        Comp <-->|"Wayland / D-Bus / XIM"| Agent
    end
    subgraph Sentry["2. gVisor Sentry（runtime/core/go/sentry）"]
        KMSDev["/dev/dri/card0（226:0）· renderD128（226:128）<br/>4 平面 Atomic KMS · EDID · sync_file · uevent"]
        Evdev["/dev/input/event0..3（13:64..67）<br/>触控 · 键盘 · 相对鼠标 · 绝对指点"]
        V4L2["/dev/video0..N（摄像头）· /dev/video32（硬解）· /dev/video33（硬编）<br/>V4L2 Capture / M2M + AhbBroker"]
    end
    Comp --> KMSDev & Evdev
    GLVK --> KMSDev & V4L2
    subgraph Host["3. Android 媒体与显示 Employee 进程"]
        KMSSrv["DisplayTrade：KmsServer（&lt;dir&gt;/kms）<br/>4 平面提交 · Dumb AHB · 3D ColorBuffer AHB 导出"]
        InHub["DisplayTrade：InputHub + AgentBridge"]
        KQ["DisplayTrade：KumquatServer + libgfxstream_backend.so"]
        REG["DisplayTrade：SyncobjRegistry · ImportedAhbStore"]
        PRES["DisplayTrade：VsyncPresenter（Tier 1/2）"]
        CODEC["CodecTrade（SharedSingleton）<br/>Java 硬解 · Rust NDK 硬编 · LocalFrameStore"]
        CAM["CameraTrade（SharedSingleton）<br/>CameraX 1.7.0 · CPU memfd · 4 槽正向 AHB 池"]
        KQ --> REG
        KMSSrv <--> REG
        KMSSrv --> PRES
        CODEC -.->|"AhbPoolSender / Receiver"| REG
        CAM -.->|"AhbPoolSender"| REG & CODEC
    end
    KMSDev --> KMSSrv & KQ
    Evdev --> InHub
    Agent -->|"P2P D-Bus dev.asl.DisplayAgent1"| InHub
    V4L2 --> CODEC & CAM
    PRES --> Surface["DisplayScreen / SurfaceFlinger HWC"]
```

显示、图形与关联媒体专题按职责分布在 `display/` 与 `media/` 两个子域：

- 本文（`display/`）：**独占虚拟 DRM/KMS 架构、分层呈现、显式同步、前台显示客户端层与跨进程 AHB 互通**
- [原生桌面、输入法与剪贴板接入](desktop.md)：虚拟 DRM/KMS + `evdev`/`udev` 热插拔、`asl-guest-agent` 与三大原生桌面（Phosh、Plasma Mobile、GNOME Shell）及 Xwayland 接入
- [渲染栈（Vulkan / Zink / MobileGlues / EGL / Box64）](rendering.md)：Vulkan 1.1–1.4 能力探测、桌面 GL 双路径、EGL/GBM/GLES 与 x86_64 隔离
- 独立媒体工种（`media/`）：[硬件视频编解码](../media/codec.md)（`CodecTrade`）、[摄像头子系统](../media/camera.md)（`CameraTrade`）与[音频子系统](../media/audio.md)（`AudioTrade`）
- 真机测量结果见[图形与桌面渲染实测](../../results/graphics-and-desktop.md)与[音频实测](../../results/audio.md)。

## 宿主无头渲染与按 API 分层呈现

`libgfxstream_backend.so` 不持有宿主 `ANativeWindow`、不创建窗口 `EGLSurface`，也不运行上游 AEMU `CompositorGl` 或 `FrameBuffer::post()`。它只执行客体 GLES/Vulkan 渲染命令并将 3D `ColorBuffer` 导出为带 `AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY` 标志的 `AHardwareBuffer`；屏幕呈现与窗口附着/分离由 `runtime/display/rust/server/src/vsync.rs` 独占线程（`asl-vsync`，基于 `ALooper` + `AChoreographer`）按 Android API 级别分层驱动：

| 呈现层级 | 适用范围 | 合成与扫描输出机制 | 同步与释放语义 |
| --- | --- | --- | --- |
| **Tier 1：`SurfaceControlPresenter`** | 默认主路径（Android 10 / API 29+ 全系直连） | `ASurfaceControl` + `ASurfaceTransaction` 原子提交；4 个 DRM 平面（`Primary` + 2×`Overlay` + `Cursor`）直接映射 HWC `DEVICE` 硬件 Overlay（`ABGR8888`/`XBGR8888` 与非 blob `ARGB8888`/`XRGB8888` 3D `ColorBuffer` 均走标准 NDK `R8G8B8A8_UNORM` AHB 直扫，2D Dumb 与硬解视频帧免 GPU 二次合成）；透传 `FB_DAMAGE_CLIPS` 局部脏区与 10-bit 色彩空间（`ASurfaceTransaction_setBufferDataSpace`）；API 30+/31+ 活跃期投票目标刷新率、空闲 200 ms 后撤销回 `0.0` | `ASurfaceTransaction_setBuffer` 透传内核 `sync_file` acquire fence；API 31+ 通过 `ASurfaceTransaction_setOnCommit` 锁存即发 `KMS_EVENT_FLIP_COMPLETE`（单 VSYNC 流水线化），旧缓冲保留至 `OnComplete` 返回真实 `latchTime` 与硬件 `previousReleaseFenceFd` 再释放；API 29–30 在 `OnComplete` 完成翻页与释放 |
| **Tier 2：`NativeEglPresenter`** | 超硬件 Overlay 能力、非 SurfaceFlinger 窗口（如 `SurfaceTexture`）或 `debug.asl.presenter=egl` 时降级 | 独立 `EGLContext` 单 Pass `samplerExternalOES` 硬件合成（`eglSwapBuffersWithDamageKHR`） | `EGL_ANDROID_native_fence_sync` GPU 侧等待 acquire fence 并导出绘制完成 release `sync_file` |

呈现调度与按 API 能力演进：

- **强制回落对照**：`adb shell setprop debug.asl.presenter egl` 可在 API 29+ 上强制走 Tier 2 做对比回归（空值恢复默认）。
- **零空闲唤醒**：静态桌面在无新 KMS 提交时停止请求 `AChoreographer` 回调并在 200 ms 冷却后撤销刷新率投票，回归无限 `ALooper_pollOnce(-1)` 阻塞。
- **多线程 ADPF 提示会话（API 33+）**：`asl-vsync` 经 `dlsym` 打开同进程多线程 `APerformanceHintSession`，在窗口附着与 `KumquatServer` 客户端/GPU 上下文变更时事件驱动扫描 `/proc/self/task/*/comm`，将 `asl-vsync`、`gfxstream` `RenderThread*` 与 `asl-kq-*` 一并纳入会话（按 TID 升序去重，上限 16 条；API 34+ 原地 `setThreads`，API 33 重建；API < 33 或无 HAL 支持时零 `/proc/self/task` 扫描）。API 36+ 在空闲态收到 `InputHub` 输入事件时限频调用 `notifyWorkloadIncrease`（活跃期经原子快检零额外唤醒）。

## 全链路显式同步（`sync_file` 与 `drm_syncobj`）

虚拟 KMS 扫描输出与 3D 渲染采用标准 Linux `sync_file` 与 `drm_syncobj` 显式同步：

1. **客户端渲染同步（原生 `sync_file` Out-Fence）**：宿主仅对跨进程/交换链所需的 GLES `EGL_SYNC_NATIVE_FENCE_ANDROID`（`eglDupNativeFenceFDANDROID`）与 Vulkan `VK_KHR_external_fence_fd`（`vkGetFenceFdKHR`）将真实内核 `sync_file` FD 登记到 `ExternalObjectManager`（上下文销毁时按 `ctxId` 自动回收未消费项），客体经 `GFXSTREAM_ACQUIRE_SYNC` + `kShareableOut` 直接导出为客体 `sync_file` 或 `drm_syncobj` 并本地 `poll(2)`（跳过 `SyncThread` + `eventfd` 桥接）；纯进程内 `EGL_SYNC_FENCE_KHR` 保持走轻量 ASG 围栏路径（免逐帧 `glFlush` 与 `SCM_RIGHTS` FD 传递）；
2. **原子提交与 HWC 围栏直通**：Sentry 将 `IN_FENCE_FD` 解析为宿主 `sync_file` 或 `eventfd` 随 `KMS_OP_ATOMIC_COMMIT`（`SCM_RIGHTS`）交给 `KmsServer`，并同步签发 `OUT_FENCE_PTR` 对应的 `sync_file` FD 返回客体；真实 `sync_file` 直接透传至 `ASurfaceTransaction_setBuffer` 在 HWC 硬件侧等待，非 `sync_file` 等待对象由 `KmsServer` 异步等待后提交；
3. **VSYNC 流水线完成与释放反馈**：API 31+ 上，`SurfaceControlPresenter` 在 `ASurfaceTransaction_setOnCommit` 触发即回传 `FrameResult::Committed`，`KmsServer` 立刻向客体发出 `KMS_EVENT_FLIP_COMPLETE`（触发 `DRM_EVENT_FLIP_COMPLETE` 与 `OUT_FENCE_PTR`）并将旧平面缓冲记入 `pending_release` 队列，待 `OnComplete` 回调携带真实硬件 `previousReleaseFenceFd` 到达后再释放引用，使客体合成器能在单个 VSYNC 周期内持续推进下一帧（API 29–30 回退至 `OnComplete` 单阶段完成）；附着窗口后的首帧锁存还会置位 `DisplayState.firstFramePresented`，供前端无缝转场精确对齐撤罩时机；
4. **窗口分离回落**：当 Android `DisplayScreen` 离开前台（`attached=false`）时，`KmsServer` 将离线配速降至 4 Hz（`250 ms`）防止后台桌面持续按 120 Hz 空转；重新附着时立即重置 `pace_timer` 零延迟唤醒恢复画面。

## Kumquat 并发模型与统一 `virtio-gpu-asg` 共享环

每个客体 `/dev/dri/{card0,renderD128}` 渲染连接独占一条到宿主 `<dir>/gpu` 的 `AF_UNIX SOCK_SEQPACKET` 连接：

- **Sentry 侧（`runtime/core/go/sentry/pkg/sentry/extensions/virtgpu/kumquat.go`）**：`kumquatConn` 在 `drmFD.mu` 保护下复用固定 `recvBuf`、`oobBuf`、`submitBuf` 与 `fdsBuf`，消除热路径堆分配；
- **宿主侧（`runtime/display/rust/server/src/{kumquat.rs,kumquat_client.rs,stream_renderer.rs}`）**：`KumquatServer` 为每个客户端连接派生独立工作线程（`asl-kq-<id>`），每线程复用栈上 `read_buf` 与 `cmd_buf`，无条件启用 `RENDERER_FLAG_USE_EXTERNAL_BLOB` 使无硬件 Vulkan 设备也可通过 `RingBlob::CreateWithShmem` 导出 ASG memfd；`VirtioGpuFrontend` 使用 `mStateMutex` 保护资源/上下文表并在锁外执行销毁；Rust `Kumquat` 仅在短暂持锁内校验资源归属并克隆 `Arc<MemoryMapping>` 钉住页映射，随即在锁外执行资源回收与经 `libnativewindow.so` `AHardwareBuffer_getNativeHandle` 配合 `/proc/self/fd` 与 `lseek` 直接提取主 DMA-BUF FD 的导出逻辑；
- **统一 `virtio-gpu-asg` 共享环参数与合批**：GLES 与 Vulkan 共用上游 `virtio-gpu-asg` 共享内存环（写缓冲 **2 MiB**、`kAsgWriteStepSize` **256 KiB**、`maxOutstanding = 7`、宿主 `kStreamBufferSize` **288 KiB**、大包分块 `1 MiB`），消除逐命令 `virtio-gpu-pipe` ioctl 与冗余 `GLProcessPipe`。客体以 `asg_context_attach` 只读附着避免覆写宿主环头，`writeFully` 小包（≤ 256 KiB）自然合批（`writeFullyAsync` 及时冲刷），`eglDestroySyncKHR` 无条件走异步 `rcDestroySyncKHRAsync`。
- **双向对称 Dekker `SEQ_CST` + 持久 `eventfd` 唤醒**：`GFXSTREAM_CONTEXT_CREATE` 时经 `KUMQUAT_CMD_ASG_ATTACH_WAKE`（`0x405`）绑定持久宿主 `eventfd`（复用 `from_host_large_xfer.ring->state` 作为 `asg_guest_state`）。客体 500 µs 纯用户态自旋后经 `DRM_IOCTL_VIRTGPU_WAIT` `VIRTGPU_WAIT_ASG_EVENT`（`0x02`）阻塞等待宿主通知，`maybeNotifyHost` 先只读检查再原子 CAS `NEED_NOTIFY → CAN_CONSUME` 去重；宿主 200 µs 自旋、唤醒客体后单次延展至 600 µs 防双睡乒乓，全路径零 `sched_yield` 并感知客体强杀退出。
- **零拷贝 3D 与零泄漏资源管理**：启用 `NativeTextureDecompression = true`（硬件 ETC2/ASTC 压缩纹理直通）、单线程 `GLSharedGroup` 异步 `glBufferData`、256 KiB 跨行纹理打包与 `AsyncUnmapBufferEnabled`；非 `VIRGL_BIND_LINEAR` 的纯 GPU 渲染目标采用惰性线性暂存分配（零匿名页开销），`GLEScontext` 析构时释放 `m_blitState.eglImageTex` / `resolveFbo`，保障 GLES 应用反复启停时宿主 `EGL mtrack` 零泄漏。

## 关键架构边界与决策依据

### 为什么由客体独占虚拟 DRM/KMS 而非在宿主实现 Wayland 合成器

移动端与桌面场景绝大多数时间都是全屏使用单一 Linux 桌面环境。把 Wayland 合成器放在 Android 宿主侧需要长期维护数十项 Wayland 协议、浮动/平铺窗口管理器与标题栏，却仍无法直接运行 Phosh、Plasma Mobile 或 GNOME Shell 这类完整原生桌面（嵌套运行反而引入双层合成与双倍 IPC）。切换到独占虚拟 DRM/KMS 后：

1. 宿主彻底删去 Smithay、libxkbcommon、SSD 标题栏与 `xwayland-satellite`，聚焦于极简稳定的虚拟硬件边界（`KmsServer`、`InputHub`、`AgentBridge`、`KumquatServer`、`ImportedAhbStore`）；硬件视频编解码与摄像头采集各自独立为按需单例工种；
2. 未修改的原生 Linux 桌面合成器直接以 DRM Master 身份驱动 4 平面硬件 Overlay（`ASurfaceControl` Tier 1 零拷贝 HWC `DEVICE` 直出），并自动获得其完整的移动触控手势、通知栏、应用启动器、窗口管理与原生 Xwayland 能力；
3. 宿主 Android 原生能力（中文/Emoji 输入法、软键盘光标追踪与遮挡同步、双向剪贴板、输出管理与软键盘开关）统一通过标准客体侧协议（`zwp_input_method_v2`/`v1`、`IBus`、`XIM`、`ext_data_control_v1`/`zwlr_data_control_v1`、`zwlr_output_manager_v1`、`sm.puri.OSK0`）由单一 `asl-guest-agent` 接入，无需任何桌面源码补丁（`AgentBridge` 协议侧亦预留 `IdleInhibit` → `KEEP_SCREEN_ON` 链路，当前 `asl-guest-agent` 暂未主动上报）。

### 为什么不支持 Vulkan 1.0

宿主硬件 Vulkan 探测要求物理设备具备硬件 GPU、API ≥ **1.1** 与 Android AHB 零拷贝扩展，明确拒绝 Vulkan 1.0 与 SwiftShader/Lavapipe 等软件驱动（完整准入条件见[硬件 Vulkan 与 WSI](rendering.md#硬件-vulkan-与-wsi)）。仅支持 Vulkan 1.0 或无硬件 Vulkan 的设备不下发 `CAPSET_GFXSTREAM_VULKAN` 与 `VK_DRIVER_FILES`，容器自动运行硬件 GLES 3.2 与 MobileGlues 桌面 GL 4.0。

### 为什么 GLES 与 Vulkan 统一使用上游 `virtio-gpu-asg`

客体默认不注入 `GFXSTREAM_TRANSPORT`，由 `HostConnection` 统一使用上游 `virtio-gpu-asg`（GLES 走 `kCapsetGfxStreamGles`，Vulkan 走 `kCapsetGfxStreamVulkan`），不再维护私有纹理上传环与 `PipeWriteCoalescer`。上游原本在 GLES 禁用 ASG 是因为频繁 `sched_yield()` 忙等导致音频线程饥饿；在补齐上述双向对称 Dekker `eventfd` 唤醒、只读附着、退出通知与 2 MiB 合批后，GLES 与 Vulkan 共享同一套高吞吐、低延迟、零死锁传输环。

### 为什么全屏 3D 不强行切换 `DRM_FORMAT_MOD_LINEAR` 走合成器 KMS Direct Scanout

虚拟 KMS 平面按 Linux DRM 规范在 `IN_FORMATS` 中仅声明 `DRM_FORMAT_MOD_LINEAR`，而 `libasl.graphics.egl.so` 导出的 3D `ColorBuffer` 保持 `DRM_FORMAT_MOD_INVALID` 以保留宿主 GPU（如 Adreno UBWC）硬件帧缓冲压缩。若通过 `zwp_linux_dmabuf_v4` scanout tranche 强迫全屏 3D 应用分配 `DRM_FORMAT_MOD_LINEAR`（`VIRGL_BIND_LINEAR`），会直接关闭 3D 渲染目标自身的硬件带宽压缩；因此保持 `MOD_INVALID` 经客体合成器零拷贝纹理采样输出至主平面，并由宿主 `SurfaceControlPresenter` 命中 Tier 1 HWC `DEVICE` 直扫。

## 容器接入与命名边界

容器开启 `--label dev.asl.display=true` 启动后，引擎按 `SHA-256(containerId)` 前 16 位十六进制确定性派生宿主目录 `<dataDir>/run/display/<hex16>` 并派生按 `display:<containerId>` 命名的独立 `DisplayTrade` Employee（如需在单个容器内替换宿主 Vulkan 驱动，如加载开源 Mesa Turnip，可同时附加 `--label dev.asl.display.vulkan-driver=<宿主 .so 绝对路径>`，详见[渲染栈](rendering.md#硬件-vulkan-与-wsi)）：

| 宿主机/Android 侧 | 容器内（统一 `asl` / `ASL` 命名） | 用途 |
| --- | --- | --- |
| `<dir>/gpu` + `<dir>/kms` | `/dev/dri/card0`（`226:0`）与 `/dev/dri/renderD128`（`226:128`） | Sentry `virtgpu` 连接宿主 `KumquatServer` 与 `KmsServer` |
| `<dir>/input` | `/dev/input/event0..3`（`13:64..67`） | Sentry `vinput` 连接宿主 `InputHub`（触控、键盘、相对鼠标、绝对指点） |
| `<dataDir>/run/codec/video` | `/dev/video32`（`81:32` 解码）、`/dev/video33`（`81:33` 编码） | Sentry V4L2 M2M 连接共享单例 `CodecTrade`（`dev.asl.codec=true` 或随 `dev.asl.display=true` 自动联动） |
| `<dataDir>/run/camera/camera` | `/dev/video0..N`（`81:0..N` 摄像头） | Sentry V4L2 Capture 连接共享单例 `CameraTrade`（`dev.asl.camera=true`） |
| `<dir>/s/`（只读 bind，覆盖预建空挂载点） | `/mnt/asl/run/display/{agent,host.env}` | 客体 `asl-guest-agent` 连接宿主 `AgentBridge`（P2P D-Bus `dev.asl.DisplayAgent1`，含运行期安全区 `SafeArea`），以及会话打开时原子写入的宿主时区（`ASL_HOST_TZ`） |
| 容器可写 `tmpfs`（`0700`） | `/mnt/asl/run/xdg` | 默认 `XDG_RUNTIME_DIR`，供客体桌面合成器自主监听 `wayland-0` |
| Sentry 内部只读 `tmpfs`（挂在 `spec.Mounts` 之后） | `/run/udev/{control,data/c*}` | 静态设备数据库与 `udev_available()` 标记，不被 `--tmpfs /run` 遮蔽（`v4l2` 与 `virtgpu` 独立挂载） |
| APK `assets/features/{display,codec}.erofs`（上游 `fsimpl/erofs` 按能力懒挂） | `/mnt/asl/opt/{graphics,codec}/` | 客体图形运行库、ICD、`bin/asl-guest-agent` 与独立编解码 VA-API 驱动 `/mnt/asl/opt/codec/lib/dri/libasl.codec.vaapi.so`（同目录 `asl_drv_video.so` 符号链接；仅在 `r.codecActive == true` 时挂载） |

引擎与 Sentry 按宿主 Kumquat `QUERY_HOST_CAPS` 与 `CodecTrade` 探测能力为初始进程与 `docker exec` 自动注入环境变量（显式 `-e` 优先）：

- **始终注入（显示容器）**：`XDG_RUNTIME_DIR=/mnt/asl/run/xdg`、`GFXSTREAM_TESTDATA_PATH=/mnt/asl/opt/graphics/lib/private`，并在 `LD_LIBRARY_PATH` 追加 `/mnt/asl/opt/graphics/lib`（不再预注入 `WAYLAND_DISPLAY`、`GFXSTREAM_TRANSPORT` 或 `MG_DIR_PATH`）。
- **按能力位条件注入**：`HOST_CAP_VULKAN` 注入 `VK_DRIVER_FILES`；仅当容器显式设置 `ASL_GL_BACKEND=zink` 且宿主置位 `HOST_CAP_ZINK` 时注入 Zink 覆盖（不满足直接报错）；当且仅当 `virtgpu` 与 `CodecTrade` 均就绪时注入 `LIBVA_DRIVER_NAME=asl` 与 `LIBVA_DRIVERS_PATH=/mnt/asl/opt/codec/lib/dri`。
- **隔离保证**：未声明对应 `dev.asl.{display,codec,camera}` 标签的容器不暴露相应设备节点或环境变量。

## 前台显示客户端层与服务端分工

显示域在 Android 侧按「服务端 Employee · 开箱即用的前台客户端库 · 旗舰 App 界面」三层解耦，整体归属可选 **`split_display`** Split APK（含 `app/display`、`runtime/display/{kotlin,rust}/{client,server}`、`contracts/parcel/display`、`contracts/proto/asl/dashboard/display.proto`、`libasl.display.client.so` 与 `assets/features/display.erofs`，通过 `DisplayDriver` `@AutoService(ContainerDriver::class)`、`DisplayActivityOverride` `@AutoService(ActivityOverride::class)` 与 `DisplayGrpcServiceContributor` `@AutoService(DashboardServiceContributor::class)` SPI 零硬编码接入 `base`；未安装 `split_display` 时，请求 `dev.asl.display=true` 或打开显示器明确抛出 `FeatureNotInstalledException`，`DisplayBridgeService` 返回 gRPC `UNIMPLEMENTED`）；`uniffi_android_library` 目标保持 `//visibility:private` 仅由同域模块封装或转出：

| 层次与模块 | 运行进程 | 职责与公开契约 |
|---|---|---|
| **服务端**（`runtime/display/{kotlin,rust}/server`） | `display:<containerId>` Employee | 注册具名子工种 `DisplayTrade`、`DisplayDriver` SPI 与 `DisplayControl`；承载 `KmsServer`、`InputHub`、`AgentBridge`、Kumquat GPU、`ImportedAhbStore` 与 `VsyncPresenter`（`libasl.display.so`、`libgfxstream_backend.so`） |
| **前台客户端层**（`runtime/display/{kotlin,rust}/client`） | 调用方前台进程（`:main`） | 消费 `libasl.display.client.so`（Jetpack `GameActivity` 4.4.2 + 纯 Rust `ALooper` 引擎），对外仅暴露两个开箱即用的公开类：`DisplayActivity`（隐藏 `GameActivity`/`mSurfaceView`/`SurfaceHolder`/`RGBA_8888` 接缝）与 `DisplayClient`（编排内部 `DisplayConnection`、`DisplayClipboardSync` 与直接转出的 UniFFI `DisplayInputClient`，一站式闭环 `BossClient` 发现、Surface 代次附着、输入通道移交、视口缩放、1.0× 软键盘光标抬升 [见软键盘输入框避让](desktop.md#软键盘输入框避让自动抬升与原生安全区)、震动与屏幕常亮） |
| **关联媒体单例**（`runtime/{codec,camera}/`） | 独立 `codec` / `camera` Employee | 按需 60 s 空闲退出单例（分别归属 `split_codec` / `split_camera`），经 `framework/media` `AhbPoolSender`/`AhbPoolReceiver` 与 `DisplayTrade` 零拷贝交换 AHB，见[硬件视频编解码](../media/codec.md)与[摄像头子系统](../media/camera.md) |
| **旗舰 App 界面**（`app/display` 与 `3rdparty/arcane`） | `:main` / `rosetta-ui` | `app/display`（归属 `split_display`）经 `DisplayActivityOverride` 接管 `MainActivity` 直出 `@AndroidEntryPoint DisplayDashboardActivity`，通过 [DisplayScreen](../../../app/display/src/main/kotlin/com/github/asl/rosetta/display/DisplayScreen.kt) 与 `DisplayController` 承载全屏显示、转场遮罩与悬浮 HUD（见[应用界面与启动管线](../../architecture/app-ui.md)）；`3rdparty/arcane` 仅在本地环境（`isRosettaBridgeAvailable() && envId === '0'`）展示显示/音频/编解码/摄像头开关与实时 `kmsActive` 状态 |
