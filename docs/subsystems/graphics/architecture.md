# 显示与图形总体架构

[文档目录](../../README.md) · [输入与外接投屏](input-and-external.md) · [桌面集成与代理](desktop-integration.md) · [客体渲染栈](rendering.md) · [硬件视频编解码](../media/codec.md) · [GPU 基准](../../results/gpu.md) · [桌面实测](../../results/desktop.md)

> 对应代码：`runtime/graphics/` · `runtime/graphics/assets/` · `app/graphics/` · `contracts/parcel/graphics/` · `contracts/abi/rust/kms/` · `contracts/abi/rust/input/` · `runtime/sentry/go/pkg/sentry/extensions/virtgpu/`

**只要容器声明 `dev.asl.graphics=true`，宿主 `GraphicsService` 就会为它启动一个独立的 Android Employee 进程（归属可选 `split_graphics` 分包），提供虚拟 DRM/KMS 显示器、7 个 Linux `evdev` 输入设备、单输出外接屏投屏以及无头硬件 GPU 加速。** 宿主侧不运行 Wayland 合成器或窗口管理器：容器里未修改的原生 Linux 桌面合成器会像在实体机上一样，以 DRM Master 身份独占 `/dev/dri/card0`，通过零拷贝硬件 Overlay 直接扫描输出到 Android 手机屏幕或外接显示器。整条链路不引入私有显示协议，也不降级为软件渲染。

## 整体架构

画面从容器内的桌面合成器与 3D 渲染栈发出，通过 Sentry 提供的虚拟 DRM 与输入设备送入宿主 `GraphicsService`，最终以零拷贝硬件图层输出到手机屏幕或外接显示器：

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器（/mnt/asl/）"]
        Comp["原生桌面合成器 · Phosh / KWin 6 / Mutter + Xwayland"]
        Agent["asl-guest-agent（Rust · login1 / IME / 剪贴板）"]
        GLVK["客体渲染栈（EGL / GBM / GLES / MobileGlues / Zink / Vulkan / VA-API）"]
        Comp --> GLVK
        Comp <-->|"Wayland / D-Bus / XIM"| Agent
    end
    subgraph Sentry["2. gVisor Sentry（extensions/virtgpu · vinput · v4l2）"]
        KMSDev["/dev/dri/card0（226:0 · 1500 MHz EDID）· renderD128（226:128）"]
        Evdev["/dev/input/event0..6（13:64..70 · 255 包 / 4096 环）"]
        V4L2["/dev/video0..N · /dev/video32..33 + AhbBroker"]
    end
    Comp --> KMSDev & Evdev
    GLVK --> KMSDev & V4L2
    subgraph Host["3. Android 显示与媒体 Employee 进程"]
        KMSSrv["GraphicsService · KmsServer（4 平面 Atomic KMS · 热切 configureDisplay）"]
        InHub["GraphicsService · InputHub（7 节点 + 逐设备几何缓存）+ AgentBridge"]
        KQ["GraphicsService · KumquatServer + libgfxstream_backend.so"]
        REG["GraphicsService · SyncobjRegistry + ImportedAhbStore"]
        PRES["GraphicsService · VsyncPresenter（Tier 1 HWC 缩放 / Tier 2 / 外接 latchTime VBlank）"]
        MEDIA["CodecService / CameraService（SharedSingleton · AhbPool）"]
        KQ --> REG
        KMSSrv <--> REG
        KMSSrv --> PRES
        MEDIA -.->|"AhbPoolSender / Receiver"| REG
    end
    KMSDev --> KMSSrv & KQ
    Evdev --> InHub
    Agent -->|"P2P D-Bus dev.asl.GraphicsAgent1"| InHub
    V4L2 --> MEDIA
    PRES --> Surface["DisplayScreen（手机屏 / 外接 Presentation 单 Surface 原子切换）"]
```

- **虚拟硬件与无头渲染（`GraphicsService`）**：每个开启图形的容器都会对应一个独立的具名子进程 `graphics:{containerId}`。它一方面提供 4 平面 Atomic KMS（`KmsServer`，将容器逻辑分辨率 `kms_w/h` 与物理窗口尺寸 `surface_w/h` 解耦，并支持运行期通过 `configureDisplay` 热切换显示模式）和 7 节点 `evdev` 输入集线器（`InputHub`），另一方面集中承载客体会话代理桥（`AgentBridge`）、多线程 Kumquat GPU 服务、外部 AHB 注册表（`ImportedAhbStore`）以及画面呈现线程 `VsyncPresenter`。
- **单输出外接屏投屏与 OLED 伴侣**：插入 USB-C DP 或 HDMI 外接显示器后，虚拟 KMS 仍保持单输出（`DSI-1`）。前台客户端会把唯一的呈现 `Surface` 在手机 `mSurfaceView` 与外接 `Presentation` 之间原子切换，同时手机屏幕切入纯黑 OLED 触控板或压感数位板伴侣模式；外接屏的分辨率预设通过 Tier 1 HWC 硬件缩放和 `configureDisplay` 热切换，无需重建 `ASurfaceControl` 或重启容器。
- **独立媒体服务零拷贝互通**：硬件视频编解码和摄像头已拆分为独立单例 `CodecService` 与 `CameraService`，通过 `framework/media` 的持久 `AhbPool` 与 `GraphicsService` 交换 `AHardwareBuffer`，详见[跨进程 AHB 缓冲池](../media/codec.md#跨进程-ahb-缓冲池ahbpool)。
- **子专题分工**：
  - 本文介绍宿主总架构、分层呈现与 HWC 外接缩放、外接 `latchTime` VBlank、显式同步、Kumquat 共享环以及前台客户端层。
  - 7 节点 `evdev`、OLED 伴侣触控板与数位板、Pointer Capture 与全面屏适配见[输入与外接投屏](input-and-external.md)。
  - DRM 热插拔、软键盘避让、`asl-guest-agent` 与原生桌面接入见[桌面集成与代理](desktop-integration.md)。
  - Vulkan、桌面 OpenGL、EGL、GBM 与 Box64 渲染桥接见[客体渲染栈](rendering.md)。

## 容器接入与接口契约

容器开启 `dev.asl.graphics=true` 后，Sentry 会自动挂载标准 Linux 显示与输入设备节点，并注入渲染所需的库路径和环境变量。完整 `dev.asl.*` 标签目录见[能力标签字典](../../guide/labels.md)，Employee 进程树与 Split 分包机制见[服务、进程树与管理链](../process/architecture.md)，宿主机运行时目录布局见[应用数据目录](../../architecture/storage-layout.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.graphics="true"` 开启显示（默认自动联动 `codec` 的 `AUTO` 模式与 `fonts` 共享）。可选 `dev.asl.graphics.vulkan-driver` 指定宿主 Vulkan 驱动，取值为 `system`、`builtin:{turnip,panvk,panvk-bifrost,radv-xclipse}`、`custom:{hex16}` 或宿主 `.so` 绝对路径，详见[硬件 Vulkan 与 WSI](rendering.md#硬件-vulkan-与-wsi) |
| **容器内设备节点** | `/dev/dri/card0`（`226:0`）、`/dev/dri/renderD128`（`226:128`）、`/dev/input/event0..6`（`13:64..70`）、`/sys/class/{drm,input}`，以及只读的 `/run/udev/{control,data/c*}`。这些节点排在 `spec.Mounts` 之后挂载，不会被 `--tmpfs /run` 遮盖 |
| **容器内挂载点** | `/mnt/asl/run/graphics/{agent,host.env}`（只读 bind，提供 P2P D-Bus `dev.asl.GraphicsAgent1` 与宿主时区 `ASL_HOST_TZ`）；`/mnt/asl/run/xdg`（`0700` 可写 `tmpfs`）；`/mnt/asl/opt/graphics/`（按需懒挂载 `lib/arm64-v8a/libasl.erofs.features.graphics.so`，详见[运行期资产](../kernel/assets-and-rootfs.md)） |
| **自动注入环境变量** | 始终注入 `XDG_RUNTIME_DIR=/mnt/asl/run/xdg` 与 `GFXSTREAM_TESTDATA_PATH=/mnt/asl/opt/graphics/lib/private`，并在 `LD_LIBRARY_PATH` 中追加 `/mnt/asl/opt/graphics/lib`（用户显式传入 `-e` 时优先）。此外按实际能力条件注入：`VK_DRIVER_FILES`、Zink 覆盖变量（仅当设置 `ASL_GL_BACKEND=zink` 且宿主具备 `HOST_CAP_ZINK`）以及 `LIBVA_*`（当 `virtgpu` 与 `CodecService` 均就绪时） |
| **宿主机进程与分包** | `OnDemand` 具名子服务 `graphics:{containerId}`（`retainSelf = true`，随父进程 `sentry` 级联停止），套接字端点位于 `{dataDir}/run/graphics/{hex16}/`（`hex16` 为 `SHA-256(containerId)` 前 16 位）。归属可选 `split_graphics` 分包；缺少该分包时抛出 `FeatureNotInstalledException`，且 `DisplayBridgeService` 返回 gRPC `UNIMPLEMENTED` |
| **权限与 FGS** | 外接投屏（`Presentation`）、Pointer Capture 与手写笔均不需要运行时危险权限，也不需要专用前台服务（FGS）类型。`runtime/graphics/kotlin/client/src/main/AndroidManifest.xml` 额外声明了可选 OEM 广播接收权限 `com.oplus.ipemanager.permission.receiver.DOUBLE_CLICK`，用于支持笔身双击切换橡皮 |
| **多容器与 Checkpoint** | 共享网络子容器不能单独开启图形功能；开启 `dev.asl.graphics` 或 `virtgpu` 的容器不支持 Checkpoint / Restore，执行时会被明确拒绝（见 `boot/devices.go`） |

`WAYLAND_DISPLAY` 与 `MG_DIR_PATH` 由容器内的会话脚本（如 `asl-desktop-session`）按需设置，不会由 Engine 或 Sentry 预先注入。

## 核心机制与不变量

### 无头渲染、HWC 分辨率预设缩放与外接 VBlank

在宿主侧，3D 渲染与屏幕显示是完全解耦的：`libgfxstream_backend.so` 只负责在后台“无头”执行 GPU 指令并导出图像缓冲，真正把图层送上屏幕的工作由独立线程 `asl-vsync` 完成。

具体来说，`libgfxstream_backend.so` 不持有宿主 `ANativeWindow`，不创建窗口 `EGLSurface`，也不运行上游 AEMU 的 `CompositorGl` 或 `FrameBuffer::post()`。它只负责执行容器传来的 GLES/Vulkan 命令，并将 3D `ColorBuffer` 导出为带 `AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY` 标志的 `AHardwareBuffer`。随后的屏幕呈现由 `runtime/graphics/rust/server/src/vsync/` 中的独占线程 `asl-vsync` 驱动，按系统版本和场景分为两层：

| 呈现层级 | 适用范围 | 合成与扫描输出机制 | 同步与释放语义 |
| --- | --- | --- | --- |
| **Tier 1：`SurfaceControlPresenter`（API 31+）** | Android 12+ 默认主路径 | 通过 `ASurfaceControl` + `ASurfaceTransaction` 原子提交，由 HWC `DEVICE` 硬件 Overlay 零拷贝直接扫描输出，支持硬件等比缩放与刷新率投票 | `setBuffer` 直接透传内核 acquire fence；`OnCommit` 锁存后立刻回报翻页完成，实现单 VSYNC 流水线；旧缓冲等待 `OnComplete` 返回真实 `latchTime` 与硬件 `previousReleaseFenceFd` 后再释放 |
| **Tier 1：`SurfaceControlPresenter`（API 29–30）** | Android 10–11 默认主路径 | 共用同一套 `ASurfaceControl` 硬件 Overlay 管线；API 30 支持刷新率投票 | `setBuffer` 透传 acquire fence；在 `OnComplete` 单阶段同时完成翻页事件回报与旧缓冲释放 |
| **Tier 2：`NativeEglPresenter`** | 超出硬件层数上限、非 SurfaceFlinger 窗口或开启 `debug.asl.presenter=egl` | 用独立 `EGLContext` 单 Pass 采样 `samplerExternalOES` 完成硬件合成，支持 `eglSwapBuffersWithDamageKHR` 局部脏区提交；离屏回退 AHB 按 `(kms_w, kms_h)` 分配后，交由 HWC 硬件放大至 `(surface_w, surface_h)` | 通过 `EGL_ANDROID_native_fence_sync` 在 GPU 侧等待 acquire fence，并导出绘制完成的 release `sync_file` |

- **解耦 `(kms_w, kms_h)` 与 `(surface_w, surface_h)` 及热切 `configureDisplay`**：`GraphicsControl.attachSurface` 将物理窗口尺寸 `(surface_w, surface_h)`（用于 `ANativeWindow`、`ASurfaceTransaction_setCrop` 与呈现视口）与容器侧 KMS 分辨率 `(kms_w, kms_h)`（用于 `KmsDisplayConfig`、EDID 与 `AgentBridge`）分开管理。外接屏提供 6 档分辨率预设：
  - `AUTO`（外接屏分辨率 `>1080p → 1080p Fit`）、`1080p Fit`、`1440p Fit`、`720p Fit`、`原生 1×` 与 `原生 2× HiDPI`。
  - `apply_viewport_layers` 仅在满足 `viewport.is_identity() && kms_w == surface_w && kms_h == surface_h` 时走直出快路径；其余情况先在 CRTC 空间完成裁剪，再等比映射到物理 Surface，交由 HWC 硬件放大。
  - 运行期切换预设时，直接调用 `GraphicsControl.configureDisplay` 刷新 KMS 分辨率、缩放比、刷新率与 ADPF 周期，无需重建 `ASurfaceControl` 或关闭外接 `Presentation`。
- **手机 `AChoreographer` 与外接 `latchTime` 锁相 VBlank**：
  - 使用手机内置屏（`is_external == false`）时，保持 `ALooper` + `AChoreographer` 驱动；静态桌面零空闲唤醒，且静止 200 ms 后自动撤销刷新率投票。
  - 使用外接屏（`is_external == true`）时，为避免 `AChoreographer` 绑定主屏 Display 0 造成刷新率错频抖动，`on_frame_result` 会把每次 `Committed`/`Presented` 返回的真实硬件 `latchTime` 写回 `last_latch_ns`；空闲时的 `WAIT_VBLANK` 与 Tier 2 EGL 节拍则由 `poll_once_timeout` 对齐 `last_latch_ns` 加上外接屏 `refresh_mhz` 的相位来触发。
- **硬件 Overlay、EDID 与多线程 ADPF（API 33+）**：
  - 虚拟 KMS 向容器暴露 4 个 DRM 平面（`Primary` + 2×`Overlay` + `Cursor`）；EDID 1.4 的最大像素时钟放宽至 `1500 MHz`，以覆盖 4K@60/120Hz 和 2K/带鱼屏 144Hz。`SurfaceControlPresenter` 最多容纳 `MAX_HW_OVERLAY_LAYERS = 8` 层硬件 Overlay。
  - 在 API 33+ 设备上，`asl-vsync` 通过 `dlsym` 打开同进程的 `APerformanceHintSession`，按 TID 升序纳入 `asl-vsync`、`RenderThread*` 与 `asl-kq-*` 线程（上限 16 线程，API 34+ 原地调用 `setThreads`）；API 36+ 在空闲状态下收到 `InputHub` 输入时，会限频调用 `notifyWorkloadIncrease`。
- **回退对照开关**：在 API 29+ 设备上，可执行 `adb shell setprop debug.asl.presenter egl` 强制走 Tier 2 做对比回归，置空属性即可恢复默认。

### 全链路显式同步与 Kumquat 共享环

为了避免画面撕裂或无谓等待，虚拟 KMS 扫描输出与 3D 渲染全链路都采用标准 Linux `sync_file` 与 `drm_syncobj` 显式同步：

1. **原生 `sync_file` Out-Fence**：宿主只对跨进程或交换链必需的 GLES `EGL_SYNC_NATIVE_FENCE_ANDROID` 和 Vulkan `VK_KHR_external_fence_fd` 登记真实内核 `sync_file` FD 到 `ExternalObjectManager`（上下文销毁时按 `ctxId` 自动回收）。容器侧通过 `GFXSTREAM_ACQUIRE_SYNC` 配合 `kShareableOut` 导出后，直接在本地 `poll(2)` 等待，跳过 `SyncThread`/`eventfd` 桥接；进程内的 `EGL_SYNC_FENCE_KHR` 则继续使用轻量 ASG 围栏。
2. **原子提交与 HWC 围栏直通**：Sentry 在发送 `KMS_OP_ATOMIC_COMMIT` 时，通过 `SCM_RIGHTS` 把 `IN_FENCE_FD` 交给 `KmsServer`，并同步签发 `OUT_FENCE_PTR` 对应的 `sync_file`。真实 `sync_file` 直接传入 `ASurfaceTransaction_setBuffer` 交给 HWC 等待。在 API 31+ 设备上，`OnCommit` 触发即刻回报 `KMS_EVENT_FLIP_COMPLETE`（推进 `DRM_EVENT_FLIP_COMPLETE` 与 `OUT_FENCE_PTR`），旧平面先暂存在 `pending_release` 中，等 `OnComplete` 回调后再释放。窗口附着后的首帧锁存时，会置位 `DisplayState.firstFramePresented`，用来对齐前端撤掉加载遮罩的时机。
3. **窗口分离降速**：当 `DisplayScreen` 退到后台或离屏（`attached = false`）时，`KmsServer` 会将刷新节拍降至 4 Hz（250 ms）；重新附着时立即重置 `pace_timer`，零延迟恢复正常帧率。

容器内每次打开 `/dev/dri/card0` 或 `/dev/dri/renderD128`，都会独占一条连向 `{dir}/gpu` 的 `AF_UNIX SOCK_SEQPACKET` 通道。GLES 与 Vulkan 命令共用上游 `virtio-gpu-asg` 共享内存环传输（详见[二进制 ABI 契约](../ipc/native-bindings.md)）：

| 维度 | 实现与关键参数 |
| --- | --- |
| **Sentry 客户端与宿主页对齐** | `virtgpu/kumquat.go` 在 `drmFD.mu` 锁保护下复用固定收发与 `oob` 缓冲，消除热路径堆分配；`hostdev.HostFence`、`gemObject` 与 `drmSyncobj` 仅在有真实客体等待者阻塞于未触发围栏时才惰性登记 `fdnotifier` epoll 监听，避免未等待或已触发的 GPU 提交产生多余的 `EPOLL_CTL_ADD/DEL` 与空队列唤醒。GEM、2D Dumb 与外部 DMA-BUF 内存对象统一通过 `hostdev.HostPageRoundUp` 按宿主页大小（4 KiB / 16 KiB）对齐，详见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容) |
| **宿主并发与导出** | `KumquatServer` 为每条连接派生独立线程 `asl-kq-{id}`（强制并发上限 `MAX_ACTIVE_CLIENTS = 128`，超限直接拒绝报错），并开启 `RENDERER_FLAG_USE_EXTERNAL_BLOB` 导出 ASG `memfd`。锁内只做归属校验并钉住 `Arc<MemoryMapping>`，在锁外完成释放与提取 AHB 主 DMA-BUF FD |
| **ASG 共享环与合批** | 写缓冲 2 MiB、`kAsgWriteStepSize` 256 KiB、`maxOutstanding = 7`、宿主 `kStreamBufferSize` 288 KiB、大包分块 1 MiB。容器侧通过 `asg_context_attach` 只读附着，≤ 256 KiB 的小包在 `writeFully` 中合批发送，`eglDestroySyncKHR` 走异步 `rcDestroySyncKHRAsync` |
| **双向 Dekker 唤醒** | `GFXSTREAM_CONTEXT_CREATE` 通过 `KUMQUAT_CMD_ASG_ATTACH_WAKE`（`0x405`）绑定持久 `eventfd`。容器侧先自旋 500 µs，再通过 `VIRTGPU_WAIT_ASG_EVENT`（`0x02`）睡眠等待；宿主侧自旋 200 µs，唤醒后单次延展至 600 µs。全程不调用 `sched_yield`，且能及时感知容器退出 |

### 前台显示客户端层与服务端分工

图形子系统在宿主机上拆分为三层——负责虚拟硬件与渲染的后台服务端、负责窗口和输入接管的可复用客户端库，以及旗舰 App 的界面外壳：

| 层次与模块 | 运行进程 | 职责与公开契约 |
| --- | --- | --- |
| **服务端**（`runtime/graphics/{kotlin,rust}/server`） | `graphics:{containerId}` Employee | 注册 `GraphicsService`、`GraphicsDriver` SPI 与 `GraphicsControl`；承载 `KmsServer`、`InputHub`（7 节点与逐设备 `GeometryPacket` 缓存）、`AgentBridge`、`KumquatServer`、`ImportedAhbStore` 以及 `VsyncPresenter`（底层原生库为 `libasl.graphics.so`、`libgfxstream_backend.so`） |
| **前台客户端层**（`runtime/graphics/{kotlin,rust}/client`） | 调用方前台进程（`:main`） | 封装 `libasl.graphics.client.so`（基于 Jetpack `GameActivity` 4.4.2 与用 Rust 驱动的 `ALooper`），对外仅暴露 `DisplayActivity`、`DisplayClient`（含 `ExternalDisplayObserver`、外接策略/模式/预设与 Pointer Capture API）以及 UniFFI `DisplayInputClient`。一站式完成单 Surface 手机/外接 `Presentation` 原子切换、直通容器 `libinput` 的虚拟触控板（`asl-touchpad`）、压感手写笔与数位板、Pointer Capture、API 36.1 键盘捕获、视口缩放、1.0× 软键盘抬升以及屏幕常亮 |
| **旗舰 App 界面**（`app/graphics` 与 `app/webui`） | `:main` / `:webui` | `app/graphics` 通过 `DisplayActivityOverride` 接管显示入口，提供全屏显示、Dashboard 与显示页的外接屏引导条、纯黑 OLED 触控板/数位板伴侣界面、自适应 ExpressKeys 栏、OLED 调暗唤醒保护以及外接屏设置面板，详见[App 与启动架构](../../architecture/app-ui.md)；`app/webui` 仅展示图形开关与实时 `kmsActive` 状态 |

## 能力边界与架构决策

以下是图形架构中几项关键取舍与硬性边界：

| 决策与边界 | 核心依据与约束 |
| --- | --- |
| **客体独占虚拟 DRM/KMS，而非宿主 Wayland 合成器** | 移动端场景以全屏单桌面为主，因此宿主专注做好虚拟硬件和跨进程原语（`KmsServer`、`InputHub`、`AgentBridge`、`KumquatServer`），让未修改的 Phosh / Plasma Mobile / GNOME Shell 以 DRM Master 身份直扫 Tier 1 HWC；输入法、剪贴板和屏幕旋转则统一由单一代理 `asl-guest-agent` 走标准协议接入。`AgentBridge` 已预留 `IdleInhibit` → `KEEP_SCREEN_ON` 链路，当前 `asl-guest-agent` 暂未主动上报 |
| **外接屏采用单输出 `Presentation` 动态切换** | 保持单输出 `DSI-1` 虚拟 KMS，插线投屏时将唯一呈现 `Surface` 原子切到外接 `Presentation`，同时手机屏切为纯黑 OLED 触控板或压感数位板。这种方案不增加任何权限，也避免了多头合成器的复杂度；当系统处于 DeX 或 Android 原生桌面模式时，按 `AUTO` 策略自动让位给系统桌面。双 CRTC 扩展多屏留作后续独立演进 |
| **拒绝 Vulkan 1.0 与软件渲染回退** | 硬件 Vulkan 只接受具备零拷贝能力的物理 GPU 且 API ≥ 1.1（准入规则见[硬件 Vulkan 与 WSI](rendering.md#硬件-vulkan-与-wsi)）。设备不满足条件时，宿主不下发 `CAPSET_GFXSTREAM_VULKAN` 与 `VK_DRIVER_FILES`，容器自动使用硬件 GLES 3.2 与 MobileGlues 桌面 GL 4.0 |
| **GLES 与 Vulkan 统一使用上游 `virtio-gpu-asg`** | 两条图形管线分别走 `kCapsetGfxStreamGles` 与 `kCapsetGfxStreamVulkan`，共用 2 MiB 合批与双向 Dekker `eventfd` 唤醒，不引入私有上传通道 |
| **全屏 3D 不强行切 `DRM_FORMAT_MOD_LINEAR` 走合成器 Direct Scanout** | 虚拟 KMS 的 `IN_FORMATS` 按 DRM 规范声明 `DRM_FORMAT_MOD_LINEAR`，而 3D `ColorBuffer` 保持 `DRM_FORMAT_MOD_INVALID`，以此保留宿主 GPU（如 Adreno UBWC）的硬件带宽压缩。如果强行改为 `LINEAR`，反而会关闭 3D 渲染目标的硬件压缩，因此选择先由合成器零拷贝采样，再交由宿主 Tier 1 HWC 直扫输出 |
| **严格隔离与错误语义** | 只有显式声明 `dev.asl.graphics=true` 的容器，才会暴露 DRM、输入设备节点和图形环境变量；缺少 `split_graphics` 分包时抛出 `FeatureNotInstalledException`；开启图形能力的容器不支持 Checkpoint / Restore |

真机实测与桌面渲染数据见[GPU 基准](../../results/gpu.md)与[原生桌面与长稳实测](../../results/desktop.md)。
