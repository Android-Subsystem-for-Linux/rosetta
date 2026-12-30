# 显示与图形总体架构

[文档目录](../../README.md) · [输入与外接投屏](input-and-external.md) · [桌面集成与代理](desktop-integration.md) · [客体渲染栈](rendering.md) · [硬件视频编解码](../media/codec.md) · [GPU 基准](../../results/gpu.md) · [桌面实测](../../results/desktop.md)

> 对应代码：`runtime/graphics/` · `runtime/graphics/assets/` · `app/graphics/` · `contracts/parcel/graphics/` · `contracts/abi/rust/kms/` · `contracts/abi/rust/input/` · `runtime/sentry/go/pkg/sentry/extensions/virtgpu/`

**宿主 `GraphicsService` 为每个声明 `dev.asl.graphics=true` 的容器派生独立 Android Employee 进程（归属可选 `split_graphics` 分包），提供虚拟 DRM/KMS 显示、7 节点 Linux `evdev` 输入、单输出外接屏投屏与无头硬件 GPU 加速服务。** 宿主不运行 Wayland 合成器或窗口管理器：容器内的未修改原生桌面合成器以 DRM Master 身份独占 `/dev/dri/card0`，经零拷贝硬件 Overlay 直扫输出至 Android 屏幕或外接显示器，不引入私有显示协议或软件渲染回退。

## 整体架构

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

- **虚拟硬件与无头渲染（`GraphicsService`）**：按容器派生具名子进程 `graphics:{containerId}`，集中承载 4 平面 Atomic KMS（`KmsServer`，支持 `kms_w/h` 与 `surface_w/h` 解耦及运行期 `configureDisplay` 热切模）、7 节点 `evdev` 输入集线器（`InputHub`）、客体会话代理桥（`AgentBridge`）、多线程 Kumquat GPU 服务、外部 AHB 注册表（`ImportedAhbStore`）与 `VsyncPresenter`。
- **单输出外接屏投屏与 OLED 伴侣**：插入 USB-C DP / HDMI 外接屏时，保留现有单输出虚拟 KMS（`DSI-1`），前台客户端将唯一呈现 `Surface` 在手机 `mSurfaceView` 与外接 `Presentation` 之间原子切换，手机端同步切入纯黑 OLED 触控板 / 压感数位板伴侣模式；外接屏分辨率预设经 Tier 1 HWC 硬件缩放与 `configureDisplay` 热切换，无需重建 `ASurfaceControl` 或重启容器。
- **独立媒体服务零拷贝互通**：硬件编解码与摄像头解耦至独立单例 `CodecService` 与 `CameraService`，经 `framework/media` 持久 `AhbPool` 与 `GraphicsService` 交换 `AHardwareBuffer`，详见[跨进程 AHB 缓冲池](../media/codec.md#跨进程-ahb-缓冲池ahbpool)。
- **子专题分工**：本文覆盖宿主总架构、分层呈现与 HWC 外接缩放、外接 `latchTime` VBlank、显式同步、Kumquat 共享环与前台客户端层；7 节点 `evdev`、OLED 伴侣触控板/数位板、Pointer Capture 与全面屏适配见[输入与外接投屏](input-and-external.md)；DRM 热插拔、软键盘避让、`asl-guest-agent` 与原生桌面接入见[桌面集成与代理](desktop-integration.md)；Vulkan / 桌面 OpenGL / EGL / GBM / Box64 见[客体渲染栈](rendering.md)。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[能力标签字典](../../guide/labels.md)，Employee 进程树与 Split 分包机制见[服务、进程树与管理链](../process/architecture.md)，宿主机运行时目录布局见[应用数据目录](../../architecture/storage-layout.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.graphics="true"` 开启显示（默认联动 `codec` `AUTO` 与 `fonts` 共享）；可选 `dev.asl.graphics.vulkan-driver` 指定宿主 Vulkan 驱动（`system` / `builtin:{turnip,panvk,panvk-bifrost,radv-xclipse}` / `custom:{hex16}` / 绝对路径），详见[硬件 Vulkan 与 WSI](rendering.md#硬件-vulkan-与-wsi) |
| **容器内设备节点** | `/dev/dri/card0`（`226:0`）、`/dev/dri/renderD128`（`226:128`）、`/dev/input/event0..6`（`13:64..70`）、`/sys/class/{drm,input}` 与只读 `/run/udev/{control,data/c*}`（后挂载于 `spec.Mounts` 之后，不被 `--tmpfs /run` 遮蔽） |
| **容器内挂载点** | `/mnt/asl/run/graphics/{agent,host.env}`（只读 bind，P2P D-Bus `dev.asl.GraphicsAgent1` 与宿主时区 `ASL_HOST_TZ`）、`/mnt/asl/run/xdg`（`0700` 可写 `tmpfs`）、`/mnt/asl/opt/graphics/`（懒挂 `lib/arm64-v8a/libasl.erofs.features.graphics.so`，机制见[运行期资产](../kernel/assets-and-rootfs.md)） |
| **自动注入环境变量** | 始终注入 `XDG_RUNTIME_DIR=/mnt/asl/run/xdg`、`GFXSTREAM_TESTDATA_PATH=/mnt/asl/opt/graphics/lib/private` 与 `LD_LIBRARY_PATH` 追加 `/mnt/asl/opt/graphics/lib`（显式 `-e` 优先）；按能力位条件注入 `VK_DRIVER_FILES`、Zink 覆盖（仅 `ASL_GL_BACKEND=zink` 且置位 `HOST_CAP_ZINK`）与 `LIBVA_*`（`virtgpu` 与 `CodecService` 均就绪时） |
| **宿主机进程与分包** | `OnDemand` 具名子服务 `graphics:{containerId}`（`retainSelf = true`，随父 `sentry` 级联停止），端点位于 `{dataDir}/run/graphics/{hex16}/`（`SHA-256(containerId)` 前 16 位）；归属可选 `split_graphics` 分包，缺包时抛出 `FeatureNotInstalledException` 且 `DisplayBridgeService` 返回 gRPC `UNIMPLEMENTED` |
| **权限与 FGS** | 外接投屏（`Presentation`）、Pointer Capture 与手写笔均零运行时危险权限、无专用 FGS 类型；`runtime/graphics/kotlin/client/src/main/AndroidManifest.xml` 额外声明可选 OEM 广播接收权限 `com.oplus.ipemanager.permission.receiver.DOUBLE_CLICK` 以支持笔身双击切橡皮 |
| **多容器与 Checkpoint** | 共享网络子容器不支持单独开启；启用 `dev.asl.graphics` 或 `virtgpu` 的容器在 Checkpoint / Restore 阶段显式拒绝（见 `boot/devices.go`） |

`WAYLAND_DISPLAY` 与 `MG_DIR_PATH` 由客体会话脚本（如 `asl-desktop-session`）按需设置，不由 Engine 或 Sentry 预注入。

## 核心机制与不变量

### 无头渲染、HWC 分辨率预设缩放与外接 VBlank

`libgfxstream_backend.so` 不持有宿主 `ANativeWindow`，也不创建窗口 `EGLSurface` 或运行上游 AEMU `CompositorGl` / `FrameBuffer::post()`。它仅执行客体 GLES/Vulkan 命令，并将 3D `ColorBuffer` 导出为带 `AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY` 标志的 `AHardwareBuffer`。屏幕呈现由 `runtime/graphics/rust/server/src/vsync/` 独占线程 `asl-vsync` 驱动：

| 呈现层级 | 适用范围 | 合成与扫描输出机制 | 同步与释放语义 |
| --- | --- | --- | --- |
| **Tier 1：`SurfaceControlPresenter`（API 31+）** | Android 12+ 默认主路径 | `ASurfaceControl` + `ASurfaceTransaction` 原子提交，HWC `DEVICE` 硬件 Overlay 零拷贝直扫与硬件等比缩放，支持刷新率投票 | `setBuffer` 透传内核 acquire fence；`OnCommit` 锁存即发翻页完成实现单 VSYNC 流水线化，旧缓冲待 `OnComplete` 返回真实 `latchTime` 与硬件 `previousReleaseFenceFd` 再释放 |
| **Tier 1：`SurfaceControlPresenter`（API 29–30）** | Android 10–11 默认主路径 | 共用同一 `ASurfaceControl` 硬件 Overlay 管线；API 30 支持刷新率投票 | `setBuffer` 透传 acquire fence；在 `OnComplete` 单阶段完成翻页事件回报与旧缓冲释放 |
| **Tier 2：`NativeEglPresenter`** | 超硬件层数上限、非 SurfaceFlinger 窗口或 `debug.asl.presenter=egl` | 独立 `EGLContext` 单 Pass `samplerExternalOES` 硬件合成，支持 `eglSwapBuffersWithDamageKHR` 局部脏区提交；离屏回退 AHB 按 `(kms_w, kms_h)` 分配后交由 HWC 硬件放大至 `(surface_w, surface_h)` | 经 `EGL_ANDROID_native_fence_sync` 在 GPU 侧等待 acquire fence 并导出绘制完成 release `sync_file` |

- **解耦 `(kms_w, kms_h)` 与 `(surface_w, surface_h)` 及热切 `configureDisplay`**：`GraphicsControl.attachSurface` 区分物理窗口尺寸 `(surface_w, surface_h)`（用于 `ANativeWindow`、`ASurfaceTransaction_setCrop` 与呈现视口）与客体 KMS 分辨率 `(kms_w, kms_h)`（用于 `KmsDisplayConfig`、EDID 与 `AgentBridge`）。外接屏支持 6 档分辨率预设（`AUTO`（`>1080p → 1080p Fit`）、`1080p Fit`、`1440p Fit`、`720p Fit`、`原生 1×`、`原生 2× HiDPI`），`apply_viewport_layers` 仅在 `viewport.is_identity() && kms_w == surface_w && kms_h == surface_h` 时走直出快路径，其余在 CRTC 空间裁剪后等比映射至物理 Surface 由 HWC 硬件放大。运行期切换预设直接调用 `GraphicsControl.configureDisplay` 刷新 KMS 分辨率、缩放比、刷新率与 ADPF 周期，不重建 `ASurfaceControl` 或拆卸 `Presentation`。
- **手机 `AChoreographer` 与外接 `latchTime` 锁相 VBlank**：手机内置屏（`is_external == false`）保持原有 `ALooper` + `AChoreographer` 驱动，静态桌面零空闲唤醒并在空闲 200 ms 后撤销刷新率投票；外接屏（`is_external == true`）规避 `AChoreographer` 绑定主屏 Display 0 导致的错频抖动，`on_frame_result` 将每次 `Committed`/`Presented` 的真实硬件 `latchTime` 回写 `last_latch_ns`，空闲 `WAIT_VBLANK` 与 Tier 2 EGL 节拍由 `poll_once_timeout` 对齐 `last_latch_ns` + 外接 `refresh_mhz` 相位触发。
- **硬件 Overlay、EDID 与多线程 ADPF（API 33+）**：虚拟 KMS 向客体暴露 4 个 DRM 平面（`Primary` + 2×`Overlay` + `Cursor`），EDID 1.4 最大像素时钟上限放宽至 `1500 MHz` 以覆盖 4K@60/120Hz 与 2K/带鱼屏 144Hz；`SurfaceControlPresenter` 最多容纳 `MAX_HW_OVERLAY_LAYERS = 8` 层硬件 Overlay。API 33+ 上 `asl-vsync` 经 `dlsym` 打开同进程 `APerformanceHintSession`，按 TID 升序纳入 `asl-vsync`、`RenderThread*` 与 `asl-kq-*`（上限 16 线程，API 34+ 原地 `setThreads`）；API 36+ 在空闲态收到 `InputHub` 输入时限频调用 `notifyWorkloadIncrease`。
- **回落对照开关**：`adb shell setprop debug.asl.presenter egl` 可在 API 29+ 强制走 Tier 2 做对比回归，置空恢复默认。

### 全链路显式同步与 Kumquat 共享环

虚拟 KMS 扫描输出与 3D 渲染统一采用标准 Linux `sync_file` 与 `drm_syncobj` 显式同步：

1. **原生 `sync_file` Out-Fence**：宿主仅对跨进程或交换链所需的 GLES `EGL_SYNC_NATIVE_FENCE_ANDROID` 与 Vulkan `VK_KHR_external_fence_fd` 登记真实内核 `sync_file` FD 至 `ExternalObjectManager`（上下文销毁按 `ctxId` 自动回收）；客体经 `GFXSTREAM_ACQUIRE_SYNC` + `kShareableOut` 导出后本地 `poll(2)`，跳过 `SyncThread`/`eventfd` 桥接。进程内 `EGL_SYNC_FENCE_KHR` 仍走轻量 ASG 围栏。
2. **原子提交与 HWC 围栏直通**：Sentry 将 `IN_FENCE_FD` 随 `KMS_OP_ATOMIC_COMMIT` 经 `SCM_RIGHTS` 交予 `KmsServer` 并同步签发 `OUT_FENCE_PTR` `sync_file`。真实 `sync_file` 直传 `ASurfaceTransaction_setBuffer` 由 HWC 等待；API 31+ 上 `OnCommit` 立刻回报 `KMS_EVENT_FLIP_COMPLETE`（推进 `DRM_EVENT_FLIP_COMPLETE` 与 `OUT_FENCE_PTR`），旧平面暂存于 `pending_release` 待 `OnComplete` 释放。附着后首帧锁存置位 `DisplayState.firstFramePresented` 对齐前端撤罩时机。
3. **窗口分离配速**：`DisplayScreen` 离屏（`attached = false`）时 `KmsServer` 降至 4 Hz（250 ms），重新附着立即重置 `pace_timer` 零延迟恢复。

每个客体 `/dev/dri/{card0,renderD128}` 连接独占一条到 `{dir}/gpu` 的 `AF_UNIX SOCK_SEQPACKET` 通道，GLES 与 Vulkan 共用同一套上游 `virtio-gpu-asg` 共享内存环（详见[二进制 ABI 契约](../ipc/native-bindings.md)）：

| 维度 | 实现与关键参数 |
| --- | --- |
| **Sentry 客户端与宿主页对齐** | `virtgpu/kumquat.go` 在 `drmFD.mu` 下复用固定收发与 `oob` 缓冲消除热路径堆分配；GEM / 2D Dumb / 外部 DMA-BUF 内存对象统一经 `hostdev.HostPageRoundUp` 按宿主页大小（4 KiB / 16 KiB）对齐，详见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容) |
| **宿主并发与导出** | `KumquatServer` 为每条连接派生 `asl-kq-{id}` 线程（强制并发上限 `MAX_ACTIVE_CLIENTS = 128`，超限拒绝报错），开启 `RENDERER_FLAG_USE_EXTERNAL_BLOB` 导出 ASG `memfd`；锁内仅校验归属并钉住 `Arc<MemoryMapping>`，锁外释放并提取 AHB 主 DMA-BUF FD |
| **ASG 共享环与合批** | 写缓冲 2 MiB、`kAsgWriteStepSize` 256 KiB、`maxOutstanding = 7`、宿主 `kStreamBufferSize` 288 KiB、大包分块 1 MiB；客体经 `asg_context_attach` 只读附着，≤ 256 KiB 小包在 `writeFully` 合批，`eglDestroySyncKHR` 走异步 `rcDestroySyncKHRAsync` |
| **双向 Dekker 唤醒** | `GFXSTREAM_CONTEXT_CREATE` 经 `KUMQUAT_CMD_ASG_ATTACH_WAKE`（`0x405`）绑定持久 `eventfd`；客体 500 µs 自旋后经 `VIRTGPU_WAIT_ASG_EVENT`（`0x02`）等待，宿主 200 µs 自旋、唤醒后单次延展至 600 µs，零 `sched_yield` 并感知客体退出 |

### 前台显示客户端层与服务端分工

| 层次与模块 | 运行进程 | 职责与公开契约 |
| --- | --- | --- |
| **服务端**（`runtime/graphics/{kotlin,rust}/server`） | `graphics:{containerId}` Employee | 注册 `GraphicsService`、`GraphicsDriver` SPI 与 `GraphicsControl`；承载 `KmsServer`、`InputHub`（7 节点与逐设备 `GeometryPacket` 缓存）、`AgentBridge`、`KumquatServer`、`ImportedAhbStore` 与 `VsyncPresenter`（`libasl.graphics.so`、`libgfxstream_backend.so`） |
| **前台客户端层**（`runtime/graphics/{kotlin,rust}/client`） | 调用方前台进程（`:main`） | 消费 `libasl.graphics.client.so`（Jetpack `GameActivity` 4.4.2 + Rust `ALooper`），对外仅暴露 `DisplayActivity`、`DisplayClient`（含 `ExternalDisplayObserver`、外接策略/模式/预设与 Pointer Capture API）与直出 UniFFI `DisplayInputClient`，一站式闭环单 Surface 手机/外接 `Presentation` 原子切换、直通客体 `libinput` 的虚拟触控板（`asl-touchpad`）、压感手写笔/数位板、Pointer Capture、API 36.1 键盘捕获、视口缩放、1.0× 软键盘抬升与屏幕常亮 |
| **旗舰 App 界面**（`app/graphics` 与 `app/webui`） | `:main` / `:webui` | `app/graphics` 经 `DisplayActivityOverride` 接管入口，提供全屏显示、Dashboard/显示页外接屏引导条、纯黑 OLED 触控板/数位板伴侣界面、自适应 ExpressKeys 栏、OLED 调暗唤醒保护与外接屏设置面板，详见[App 与启动架构](../../architecture/app-ui.md)；`app/webui` 仅展示能力开关与实时 `kmsActive` 状态 |

## 能力边界与架构决策

| 决策与边界 | 核心依据与约束 |
| --- | --- |
| **客体独占虚拟 DRM/KMS，而非宿主 Wayland 合成器** | 移动端以全屏单桌面为主；宿主专注虚拟硬件与跨进程原语（`KmsServer`/`InputHub`/`AgentBridge`/`KumquatServer`），未修改的 Phosh / Plasma Mobile / GNOME Shell 以 DRM Master 直扫 Tier 1 HWC，输入法、剪贴板与旋转经单一 `asl-guest-agent` 走标准协议接入。`AgentBridge` 已预留 `IdleInhibit` → `KEEP_SCREEN_ON` 链路，当前 `asl-guest-agent` 暂未主动上报 |
| **外接屏采用单输出 `Presentation` 动态切换** | 保留单输出 `DSI-1` 虚拟 KMS，插线投屏时将唯一呈现 `Surface` 原子切换至外接 `Presentation` 并将手机屏转为纯黑 OLED 触控板/压感数位板，零新增权限、零多头合成器复杂度；系统处于 DeX / Android 原生桌面模式时按 `AUTO` 策略自动退让。双 CRTC 扩展多屏留作后续独立演进 |
| **拒绝 Vulkan 1.0 与软件渲染回退** | 仅接受硬件 GPU 且 Vulkan ≥ 1.1 的零拷贝设备（准入规则见[硬件 Vulkan 与 WSI](rendering.md#硬件-vulkan-与-wsi)）；不满足时不下发 `CAPSET_GFXSTREAM_VULKAN` 与 `VK_DRIVER_FILES`，容器自动运行硬件 GLES 3.2 与 MobileGlues 桌面 GL 4.0 |
| **GLES 与 Vulkan 统一使用上游 `virtio-gpu-asg`** | 两条管线分别走 `kCapsetGfxStreamGles` 与 `kCapsetGfxStreamVulkan`，共享 2 MiB 合批与双向 Dekker `eventfd` 唤醒，零私有上传路径 |
| **全屏 3D 不强行切 `DRM_FORMAT_MOD_LINEAR` 走合成器 Direct Scanout** | 虚拟 KMS `IN_FORMATS` 按 DRM 规范声明 `DRM_FORMAT_MOD_LINEAR`，而 3D `ColorBuffer` 保持 `DRM_FORMAT_MOD_INVALID` 以保留宿主 GPU（如 Adreno UBWC）硬件压缩；强切 `LINEAR` 会关闭 3D 渲染目标的带宽压缩，因此保持经合成器零拷贝采样后由宿主 Tier 1 HWC 直扫 |
| **严格隔离与错误语义** | 未声明 `dev.asl.graphics=true` 的容器不暴露 DRM/输入节点与图形环境变量；缺失 `split_graphics` 抛出 `FeatureNotInstalledException`；启用图形的容器拒绝 Checkpoint / Restore |

真机实测与桌面渲染数据见[GPU 基准](../../results/gpu.md)与[原生桌面与长稳实测](../../results/desktop.md)。
